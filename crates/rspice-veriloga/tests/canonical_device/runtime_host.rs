use super::{Command, scratch};
use std::path::PathBuf;

/// Resolve one matching runtime and matrix pair for the host rustc. A glob
/// can silently pick stale or incompatible artifacts from another build.
/// All devices in the fixture share this one dependency build and executable.
fn runtime_libraries() -> ([PathBuf; 2], Vec<String>) {
    let built = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--locked",
            "--offline",
            "-j",
            "1",
            "-p",
            "rspice-veriloga-runtime",
            "--lib",
            "--features",
            "serde,test-support",
            "--message-format=json",
        ])
        .output()
        .expect("resolve generated model runtime");
    assert!(
        built.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&built.stderr),
        String::from_utf8_lossy(&built.stdout)
    );
    let mut result = [PathBuf::new(), PathBuf::new()];
    let mut search = Vec::new();
    for line in built
        .stdout
        .split(|&c| c == b'\n')
        .filter(|line| !line.is_empty())
    {
        let msg: serde_json::Value = serde_json::from_slice(line).unwrap();
        // In particular windows-sys can install windows.lib in a package
        // build-script search directory outside target/deps.
        if let Some(paths) = msg["linked_paths"].as_array() {
            search.extend(paths.iter().filter_map(|p| p.as_str()).map(String::from));
        }
        let index = match msg["target"]["name"].as_str() {
            Some("rspice_veriloga_runtime") => 0,
            Some("rspice_matrix") => 1,
            _ => continue,
        };
        if let Some(files) = msg["filenames"].as_array() {
            for path in files
                .iter()
                .filter_map(|p| p.as_str())
                .filter(|p| p.ends_with(".rlib"))
            {
                result[index] = PathBuf::from(path);
            }
        }
    }
    assert!(result.iter().all(|p| p.is_file()), "{result:?}");
    (result, search)
}

pub(super) fn run(name: &str, code: &str) {
    compile_and_run(name, code, false);
}

/// Exercise both debug and optimized emitted code independently of the
/// profile used to compile the Verilog-A compiler itself.
pub(super) fn run_both(name: &str, code: &str) {
    compile_and_run(name, code, false);
    compile_and_run(name, code, true);
}

fn compile_and_run(name: &str, code: &str, optimize: bool) {
    let root = scratch().join(name);
    std::fs::create_dir_all(&root).unwrap();
    let main = root.join("main.rs");
    std::fs::write(&main, code).unwrap();
    let binary = root.join(format!("probe{}", std::env::consts::EXE_SUFFIX));
    let ([runtime, matrix], search) = runtime_libraries();
    let mut compiler = Command::new("rustc");
    if optimize {
        compiler.arg("-O");
    }
    for path in search {
        compiler.arg("-L").arg(path);
    }
    let output = compiler
        .arg("--edition=2024")
        .args(["-A", "warnings"])
        .arg("--extern")
        .arg(format!("rspice_veriloga_runtime={}", runtime.display()))
        .arg("--extern")
        .arg(format!("rspice_matrix={}", matrix.display()))
        .arg("-L")
        .arg(format!("dependency={}", matrix.parent().unwrap().display()))
        .arg("-o")
        .arg(&binary)
        .arg(main)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result = Command::new(binary).output().unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
