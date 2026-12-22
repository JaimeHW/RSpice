use std::env;
use std::path::PathBuf;

fn main() {
    // Limit build-script invalidation to its actual inputs on every target.
    println!("cargo:rerun-if-changed=build.rs");
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_family = env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();
    let native_enabled = env::var_os("CARGO_FEATURE_NATIVE").is_some();
    // Digital processes compile to machine code on the two instruction sets
    // with a backend, and in the browser to WebAssembly its worker installs.
    println!("cargo::rustc-check-cfg=cfg(digital_kernels)");
    if native_enabled && matches!(target_arch.as_str(), "x86_64" | "aarch64")
        || env::var_os("CARGO_FEATURE_WASM_JIT").is_some() && target_arch == "wasm32"
    {
        println!("cargo::rustc-cfg=digital_kernels");
    }
    if native_enabled && target_arch == "aarch64" && target_family == "unix" {
        let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
        let source = root.join("src/native/aarch64_runtime.c");
        println!("cargo:rerun-if-changed={}", source.display());
        cc::Build::new()
            .file(&source)
            .warnings(true)
            .extra_warnings(true)
            .compile("rspice_veriloga_aarch64_runtime");
    }
}
