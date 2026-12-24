//! Build metadata for `rspice --version`, health documents, structured fatal
//! diagnostics, and run summaries.
//!
//! Emits `RSPICE_BUILD_TARGET`, `RSPICE_BUILD_PROFILE`, and
//! `RSPICE_BUILD_COMMIT`. The commit comes from `git rev-parse HEAD`, or from
//! a `RSPICE_BUILD_COMMIT` environment variable (exactly 40 hex characters)
//! so source-tarball and reproducible builds can pin provenance without a git
//! checkout. It falls back to `unknown` when neither is available.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    // Control-script dispatch, transient integration, and checkpointing can
    // exceed MSVC's default 1 MiB main-thread stack even for a small RC deck.
    // Reserve 8 MiB for the executable; Windows commits pages only on demand.
    // Test harness threads and other host binaries retain their own policy.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=rspice=/STACK:8388608");
        // The shell and security libraries, with all that they load themselves, are a large part
        // of the program's start. Few runs call one: the folders of a user's profile are asked
        // for only where the environment does not name them.
        for library in ["shell32", "combase", "advapi32"] {
            println!("cargo:rustc-link-arg-bin=rspice=/DELAYLOAD:{library}.dll");
        }
        println!("cargo:rustc-link-arg-bin=rspice=delayimp.lib");
    }
    println!(
        "cargo:rustc-env=RSPICE_BUILD_TARGET={}",
        std::env::var("TARGET").unwrap_or_default()
    );
    println!(
        "cargo:rustc-env=RSPICE_BUILD_PROFILE={}",
        std::env::var("PROFILE").unwrap_or_default()
    );
    println!(
        "cargo:rustc-env=RSPICE_BUILD_COMMIT={}",
        resolved_build_commit()
    );
}

fn resolved_build_commit() -> String {
    println!("cargo:rerun-if-env-changed=RSPICE_BUILD_COMMIT");
    if let Ok(configured) = std::env::var("RSPICE_BUILD_COMMIT") {
        return normalize_commit(&configured).unwrap_or_else(|| {
            panic!("RSPICE_BUILD_COMMIT must be exactly 40 hexadecimal characters")
        });
    }

    register_git_revision_inputs();
    git_output(&["rev-parse", "HEAD"])
        .and_then(|value| normalize_commit(&value))
        .unwrap_or_else(|| "unknown".to_string())
}

fn normalize_commit(value: &str) -> Option<String> {
    let value = value.trim();
    (value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn register_git_revision_inputs() {
    // HEAD belongs to this worktree. Its symbolic target, when present,
    // is the only branch whose movement changes the recorded commit.
    // Watching an unrelated main can relink a detached verification CLI
    // between the cold and warm Verilog-A runs.
    if let Some(path) = git_output(&["rev-parse", "--git-path", "HEAD"]) {
        emit_rerun_path(&path);
    }
    if let Some(reference) = git_output(&["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git_output(&["rev-parse", "--git-path", &reference])
    {
        emit_rerun_path(&path);
    }
}

fn emit_rerun_path(path: &str) {
    let path = PathBuf::from(path);
    let path = if path.is_absolute() {
        path
    } else {
        Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join(path)
    };
    println!("cargo:rerun-if-changed={}", path.display());
}

fn git_output(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(std::env::var("CARGO_MANIFEST_DIR").ok()?)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}
