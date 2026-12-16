use super::{Command, generated_parts, indent, scratch};
use std::fmt::Write;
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

fn add_device(code: &mut String, name: &str, body: &str) {
    let parameters = if name == "znd" {
        "parameter real beta=1;"
    } else {
        ""
    };
    let src = format!(
        "module dut(x,y); inout x,y; electrical x,y; {parameters} real aux; analog begin {body} end endmodule"
    );
    let (state, stamp, noise) = generated_parts(&src, name);
    writeln!(code,"mod {name} {{ pub mod state {{\n{}\n}} pub mod stamp {{\n{}\n}} pub mod noise {{\n{}\n}} pub use state::Instance; }}",indent(&state),indent(&stamp),indent(&noise)).unwrap();
}

#[test]
fn generated_filters_stamp_retry_and_resume_with_the_real_runtime() {
    let root = scratch().join("filter-histories");
    std::fs::create_dir_all(&root).unwrap();
    let mut code = "extern crate rspice_veriloga_runtime as runtime;\n".to_string();
    for (name, body) in [
        ("limited", "I(y)<+slew(V(x),2,-1);"),
        ("rate", "I(y)<+slew(V(x),1+0.25*V(x));"),
        (
            "combined",
            "aux=zi_nd(V(x),'{1},'{1},0.25,0); I(y)<+aux+idtmod(V(x),0,10); if(V(x)>0) $finish(2);",
        ),
        ("fixed", "I(y)<+absdelay(V(x,y),0.25);"),
        ("moving", "I(y)<+absdelay(V(x),0.125*V(x),0.5);"),
        (
            "mixed_delay",
            "I(y)<+ddx(absdelay(V(x),0.125*V(x),0.5),V(x));",
        ),
        ("delay_cap", "I(y)<+ddt(absdelay(V(x),0.25));"),
        ("asym", "I(y)<+laplace_nd(V(x),'{2},'{1,3});"),
        ("cancel", "I(y)<+laplace_nd(V(x),'{0,2},'{0,1,3});"),
        (
            "pair",
            "aux=laplace_zp(V(x),,'{-1,0}); I(y)<+laplace_nd(aux,'{1},'{1,1});",
        ),
        ("feed", "I(y)<+2*V(x)+3*laplace_np(V(x,y),'{1},'{-1,0});"),
        ("cap", "I(y)<+ddt(laplace_zd(V(x),,'{1,1}));"),
        ("origin", "I(y)<+laplace_nd(V(x),'{2},'{0,1},1e-4);"),
        ("tol", "I(y)<+laplace_nd(V(x),'{2},'{1,3},1e-4);"),
        ("znd", "aux=zi_nd(V(x,y),'{beta},'{1,-0.5},1,0); I(y)<+aux;"),
        ("znp", "aux=zi_np(V(x),'{1},'{0.5,0},1,0); I(y)<+aux;"),
        ("zzp", "aux=zi_zp(V(x),'{0,0},'{0.5,0},1,0); I(y)<+aux;"),
        ("zzd", "aux=zi_zd(V(x),'{0,0},'{1,-0.5},1,0); I(y)<+aux;"),
        ("zramp", "I(y)<+zi_nd(V(x),'{1},'{1},1,0.5,0.25);"),
        (
            "zchain",
            "aux=zi_nd(V(x),'{1},'{1,-0.5},1,0); I(y)<+laplace_nd(aux,'{1},'{1,1});",
        ),
    ] {
        add_device(&mut code, name, body);
    }
    code.push_str(include_str!("filter_host.rs"));
    let main = root.join("main.rs");
    std::fs::write(&main, code).unwrap();
    let binary = root.join(format!("probe{}", std::env::consts::EXE_SUFFIX));
    let ([runtime, matrix], search) = runtime_libraries();
    let mut compiler = Command::new("rustc");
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
