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
        // These fixtures invoke the host rustc directly. Cargo's default
        // target can be a different architecture during cross builds.
        let host = Command::new("rustc")
            .args(["--print", "host-tuple"])
            .output()
            .expect("query rustc host target");
        assert!(
            host.status.success(),
            "{}",
            String::from_utf8_lossy(&host.stderr)
        );
        let host = std::str::from_utf8(&host.stdout).unwrap().trim();
        let cargo = Command::new(env!("CARGO"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "build",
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
