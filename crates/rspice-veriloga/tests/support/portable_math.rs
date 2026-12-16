//! Compile the direct-rustc fixtures with the same pinned, no-dependency math
//! kernels as their host. An isolated target avoids locks against the test
//! harness and avoids selecting stale rlibs by wildcard from target/deps.
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

pub fn rustc() -> Command {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    let library = LIB.get_or_init(|| {
        let executable = std::env::current_exe().unwrap();
        let target = executable.parent().unwrap().join("fixture-math");
        let cargo = Command::new(env!("CARGO"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "build",
                "--offline",
                "--locked",
                "--release",
                "-p",
                "fpmath",
                "--target-dir",
            ])
            .arg(&target)
            .output()
            .expect("compile portable math for direct-rustc model fixtures");
        assert!(
            cargo.status.success(),
            "{}",
            String::from_utf8_lossy(&cargo.stderr)
        );
        target.join("release/libfpmath.rlib")
    });
    let mut command = Command::new("rustc");
    command
        .arg("--extern")
        .arg(format!("fpmath={}", library.display()));
    command
}
