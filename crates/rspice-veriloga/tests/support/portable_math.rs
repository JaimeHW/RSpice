//! Compile the direct-rustc fixtures with the same pinned, no-dependency math
//! kernels as their host. An isolated target avoids locks against the test
//! harness and avoids selecting stale rlibs by wildcard from target/deps.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

// Selecting a non-member with `cargo build -p fpmath` at the workspace
// root makes Cargo load unrelated packages, even in offline mode. Give
// Cargo just the real runtime's exact dependency and its locked checksum.
// Each test process owns its manifest. Cargo serializes the shared target.
fn math_fixture(target: &Path) -> PathBuf {
    let project = target.join(format!("manifest-{}", std::process::id()));
    fs::create_dir_all(&project).unwrap();
    let dependency = include_str!("../../../rspice-veriloga-runtime/Cargo.toml")
        .lines()
        .find(|line| line.starts_with("fpmath = "))
        .expect("runtime must declare the portable math dependency");
    let package = include_str!("../../../../Cargo.lock")
        .split("[[package]]")
        .find(|section| section.trim_start().lines().next() == Some("name = \"fpmath\""))
        .expect("portable math must be locked");
    fs::write(project.join("lib.rs"), "").unwrap();
    fs::write(
        project.join("Cargo.toml"),
        format!(
            r#"[workspace]
[package]
name = "fixture-math"
version = "0.0.0"
edition = "2024"
[lib]
path = "lib.rs"
[dependencies]
{dependency}
"#
        ),
    )
    .unwrap();
    fs::write(
        project.join("Cargo.lock"),
        format!(
            r#"version = 4
[[package]]
name = "fixture-math"
version = "0.0.0"
dependencies = ["fpmath"]
[[package]]{package}"#
        ),
    )
    .unwrap();
    project
}

pub fn rustc() -> Command {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    let library = LIB.get_or_init(|| {
        let executable = std::env::current_exe().unwrap();
        // The target may live outside the checkout, where rustup selects a
        // different toolchain. Keep the caller's working directory and give
        // each compiler version a separate rlib, even with concurrent tests.
        let host = Command::new("rustc")
            .arg("-vV")
            .output()
            .expect("query rustc host target");
        assert!(
            host.status.success(),
            "{}",
            String::from_utf8_lossy(&host.stderr)
        );
        let version = blake3::hash(&host.stdout).to_hex();
        let target = executable
            .parent()
            .unwrap()
            .join("fixture-math")
            .join(&version[..16]);
        // Direct rustc targets the host even during a cross build.
        let host = std::str::from_utf8(&host.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .expect("rustc -vV host triple");
        let project = math_fixture(&target);
        let cargo = Command::new(env!("CARGO"))
            .args(["build", "--manifest-path"])
            .arg(project.join("Cargo.toml"))
            .env("RUSTC", "rustc")
            .args([
                "--offline",
                "--locked",
                "--release",
                "-p",
                "fpmath",
                "--target",
                host,
                "--target-dir",
            ])
            .arg(&target)
            .output()
            .expect("compile portable math for direct-rustc model fixtures");
        for file in ["Cargo.toml", "Cargo.lock", "lib.rs"] {
            fs::remove_file(project.join(file)).unwrap();
        }
        fs::remove_dir(project).unwrap();
        assert!(
            cargo.status.success(),
            "{}",
            String::from_utf8_lossy(&cargo.stderr)
        );
        target.join(host).join("release/libfpmath.rlib")
    });
    let mut command = Command::new("rustc");
    let mut argument = std::ffi::OsString::from("fpmath=");
    argument.push(library);
    command.arg("--extern").arg(argument);
    command
}
