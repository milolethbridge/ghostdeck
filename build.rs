use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=LIBGHOSTTY_VT_DIR");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    let lib_root = if let Ok(dir) = env::var("LIBGHOSTTY_VT_DIR") {
        PathBuf::from(dir)
    } else {
        // Default local vendor directory populated by scripts/fetch-libghostty-vt.ps1
        let candidates = [
            manifest_dir.join("vendor/libghostty-vt/ghostty-vt-1.1.0-x86_64-windows-gnu"),
            manifest_dir.join("vendor/libghostty-vt"),
        ];
        candidates
            .into_iter()
            .find(|p| p.join("lib").exists())
            .unwrap_or_else(|| {
                panic!(
                    "libghostty-vt not found. Run `powershell -File scripts/fetch-libghostty-vt.ps1` \
                     or set LIBGHOSTTY_VT_DIR to the extracted libghostty-vt directory."
                );
            })
    };

    let lib_dir = lib_root.join("lib");
    println!("cargo:rustc-link-search=native={}", lib_dir.display());

    if target_os == "windows" {
        let static_lib = lib_dir.join("ghostty-vt-static.lib");
        if static_lib.exists() {
            // Link statically so ghostdeck.exe is a single self-contained native binary.
            println!("cargo:rustc-link-lib=static=ghostty-vt-static");
            println!("cargo:rerun-if-changed={}", static_lib.display());
        } else {
            println!("cargo:rustc-link-lib=dylib=ghostty-vt");
        }
    } else {
        println!("cargo:rustc-link-lib=ghostty-vt");
    }
}
