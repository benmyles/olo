use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let vendor_dir = repo_root.join("vendor/ghostty-vt");
    let include_dir = vendor_dir.join("include");

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    // (musl: a program built static, to run on any Linux of its machine, as Olo Agent
    // Armada's daemon for hosts is. The library is built for it apart: zig's own libc
    // calls differ.)
    let musl = env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "musl");
    let target_subdir = match (os.as_str(), arch.as_str()) {
        ("linux", "x86_64") if musl => "x86_64-linux-musl",
        ("linux", "aarch64") if musl => "aarch64-linux-musl",
        ("linux", "x86_64") => "x86_64-linux-gnu",
        ("linux", "aarch64") => "aarch64-linux-gnu",
        ("macos", "aarch64") => "aarch64-macos",
        ("macos", "x86_64") => "x86_64-macos",
        (o, a) => panic!("unsupported target for libghostty-vt: {a}-{o}"),
    };

    let lib_dir = env::var("GHOSTTY_VT_LIB_DIR").map(PathBuf::from).unwrap_or_else(|_| vendor_dir.join("lib").join(target_subdir));
    let lib_path = lib_dir.join("libghostty-vt.a");

    println!("cargo:rerun-if-env-changed=GHOSTTY_VT_LIB_DIR");
    println!("cargo:rerun-if-changed={}", lib_path.display());
    println!("cargo:rerun-if-changed={}", include_dir.join("ghostty/vt.h").display());

    if !lib_path.exists() {
        panic!("libghostty-vt.a not found at {}. Run `git lfs pull` or `tools/build-ghostty-vt.sh --target {target_subdir}`.", lib_path.display());
    }

    // Detect an unpulled Git LFS pointer file before the linker fails cryptically.
    let mut head = [0; 42];
    if fs::File::open(&lib_path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head.starts_with(b"version https://git-lfs.github.com/spec/v1") {
        panic!("{} is a Git LFS pointer, not the static archive. Run `git lfs pull` or `tools/build-ghostty-vt.sh --target {target_subdir}`.", lib_path.display());
    }

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
    // (musl's maths are in its libc: there is no libm to name, and naming one fails
    // the link.)
    if os != "macos" && !musl {
        println!("cargo:rustc-link-lib=m");
    }

    let header = include_dir.join("ghostty/vt.h");
    generate_bindings(&header, &include_dir, musl);
}

fn generate_bindings(header: &Path, include_dir: &Path, musl: bool) {
    let mut builder = bindgen::Builder::default().header(header.to_str().unwrap()).clang_arg(format!("-I{}", include_dir.display())).clang_arg("-DGHOSTTY_STATIC");
    // For a musl target, the compiler's own headers and nothing else: the library's
    // header asks only for `stdint.h`, `stddef.h`, `stdbool.h` and `limits.h`, which
    // clang has. Left to itself clang looks in `/usr/include` first for such a target
    // (a musl system keeps its libc's headers there), and finds this computer's: another
    // libc's, and another machine's where the target is arm64 ("gnu/stubs-32.h file not
    // found", from `limits.h`).
    if musl {
        builder = builder.clang_arg("-ffreestanding");
        let own = std::process::Command::new("clang")
            .arg("-print-resource-dir")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()).join("include"));
        if let Some(own) = own.filter(|dir| dir.join("stdint.h").is_file()) {
            builder = builder.clang_args(["-nostdinc".to_owned(), "-isystem".to_owned(), own.display().to_string()]);
        }
    }
    let bindings = builder
        .allowlist_function("ghostty_.*")
        .allowlist_type("Ghostty.*")
        .allowlist_var("GHOSTTY_.*")
        .prepend_enum_name(false)
        .layout_tests(false)
        .derive_default(true)
        .derive_debug(true)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("unable to generate libghostty-vt bindings");

    let out_path = PathBuf::from(env::var("OUT_DIR").unwrap()).join("ghostty_vt_bindings.rs");
    bindings.write_to_file(&out_path).expect("couldn't write bindings");
}
