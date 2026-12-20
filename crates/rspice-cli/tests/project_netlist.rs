//! Native project preparation and the standalone deck consumed by hardware CI.
mod common;
use common::{TestDirectory, passed, read_json, test_dir};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn project() -> TestDirectory {
    let temp = test_dir("project");
    for name in ["bench.rspiceproj", "vendor.inc", "params.inc"] {
        fs::copy(
            Path::new("tests/fixtures/cli_release").join(name),
            temp.join(name),
        )
        .unwrap();
    }
    temp
}

fn command(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args(["--isolated", "--error-format", "json"])
        .args(args)
        .output()
        .unwrap()
}
fn export(dir: &Path, args: &[&str]) -> Output {
    let mut flags = vec!["netlist", "bench.rspiceproj", "-o", "deck.cir"];
    flags.extend_from_slice(args);
    command(dir, &flags)
}
fn refused(result: &Output, code: i32) -> Value {
    assert_eq!(
        result.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.is_empty());
    let diagnostic: Value = serde_json::from_slice(&result.stderr).unwrap();
    assert_eq!(diagnostic["error"]["exit_code"], code);
    diagnostic["error"].clone()
}

#[test]
fn exports_runnable_hierarchy_and_follows_include_origins() {
    let dir = project();
    fs::create_dir(dir.join("search")).unwrap();
    fs::rename(dir.join("params.inc"), dir.join("search/params.inc")).unwrap();
    passed(&export(&dir, &["-I", "search"]));
    let report = read_json(&dir.join("deck.cir.json"));
    assert_eq!(report["schema"], "rspice.project.netlist");
    assert_eq!(report["top"], "user/top/schematic");
    assert_eq!(report["preparation"]["tasks"], 1);
    assert_eq!(report["hierarchy"][0]["instance"], "/Xload");
    let deck = fs::read_to_string(dir.join("deck.cir")).unwrap();
    assert!(!deck.contains("__rspice_project__/"));
    let lines: Vec<_> = deck.lines().collect();
    let map = report["source_map"].as_array().unwrap();
    let included = map
        .iter()
        .find(|row| {
            row["file"]
                .as_str()
                .is_some_and(|p| p.ends_with("params.inc"))
        })
        .unwrap();
    assert_eq!(included["source_line"], 1);
    assert_eq!(
        lines[included["line"].as_u64().unwrap() as usize - 1],
        ".param vscale=1"
    );
    let gain = map.iter().find(|row| row["component"] == 12).unwrap();
    assert_eq!(gain["instance"], "/Xload/Xgain");
    assert_eq!(gain["cell_view"], "user/load/schematic");
    assert!(lines[gain["line"].as_u64().unwrap() as usize - 1].starts_with("Xgain p n "));
    assert_eq!(report["hdl"][0]["module"], "gain");
    assert!(
        dir.join(report["hdl"][0]["path"].as_str().unwrap())
            .is_file()
    );
    assert!(!report["models"].as_array().unwrap().is_empty());
    // Consume the exported copy after making the project's include root unavailable.
    fs::remove_file(dir.join("vendor.inc")).unwrap();
    passed(&command(
        &dir,
        &["run", "deck.cir", "--format", "csv", "-o", "op.csv"],
    ));
    let op = fs::read_to_string(dir.join("op.csv")).unwrap();
    let out = op
        .lines()
        .find_map(|row| row.strip_prefix("V(OUT),"))
        .unwrap()
        .parse::<f64>()
        .unwrap();
    assert!((out - 0.5).abs() < 1e-12);
}

#[test]
fn unresolved_master_or_top_keeps_the_last_complete_export() {
    let dir = project();
    passed(&export(&dir, &[]));
    let prior = ["deck.cir", "deck.cir.json", "deck.cir.sources/1/gain.va"]
        .map(|name| (name, fs::read(dir.join(name)).unwrap()));
    let missing = refused(&export(&dir, &["--top", "user/missing/schematic"]), 65);
    assert_eq!(missing["code"], "project.invalid_input");
    assert!(
        missing["message"]
            .as_str()
            .unwrap()
            .contains("user/missing/schematic")
    );
    let path = dir.join("bench.rspiceproj");
    let mut source = read_json(&path);
    source["workspace"]["schematic_buffers"]["user/load/schematic"]["components"][2]["library_cell"]
        ["cell"] = "broken_gain".into();
    fs::write(path, source.to_string()).unwrap();
    let error = refused(&export(&dir, &[]), 65);
    assert!(
        error["message"].as_str().unwrap().contains("broken_gain"),
        "{error}"
    );
    for (name, contents) in prior {
        assert_eq!(fs::read(dir.join(name)).unwrap(), contents);
    }
}

#[test]
fn rejects_aliases_before_creating_the_companion_tree_and_rolls_back_failed_receipts() {
    let dir = project();
    for output in [
        "bench.rspiceproj",
        "vendor.inc",
        "./params.inc",
        "deck.cir",
        "deck.cir.sources/1/gain.va",
    ] {
        refused(&export(&dir, &["--summary", output]), 2);
        assert!(!dir.join("deck.cir").exists());
        assert!(!dir.join("deck.cir.sources").exists());
    }
    fs::write(dir.join("deck.cir"), "previous").unwrap();
    refused(&export(&dir, &["--summary", "missing/report.json"]), 73);
    assert_eq!(
        fs::read_to_string(dir.join("deck.cir")).unwrap(),
        "previous"
    );
    assert!(!dir.join("deck.cir.sources").exists());
}

#[test]
fn reads_linked_native_library_files_without_changing_them() {
    use rspice_project::{
        LibraryReference, decode_project_text, library_folder::write_library_file,
        serialize_project_file,
    };
    let dir = project();
    let path = dir.join("bench.rspiceproj");
    let mut project = decode_project_text(&fs::read_to_string(&path).unwrap(), Some(&path))
        .unwrap()
        .file;
    let id = "a30185a0-30d5-4c04-908c-64a47202fc22".parse().unwrap();
    let image = project
        .workspace
        .library_image(&project.libraries, "user", id)
        .unwrap();
    for member in image.files() {
        let encoded = image.encode(&member, 1).unwrap().unwrap();
        write_library_file(&dir.join("lib"), &member, &encoded.bytes).unwrap();
    }
    let reference = LibraryReference::new(
        "user",
        rspice_design::library::folder::LibraryPath::new("lib").unwrap(),
        id,
    );
    project.libraries.insert_reference(reference);
    fs::write(&path, serialize_project_file(&project).unwrap()).unwrap();
    let result = export(&dir, &["--summary", "-"]);
    passed(&result);
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        report["library_files"].as_array().unwrap().len(),
        image.files().len()
    );
    let path = report["library_files"][0]["path"].as_str().unwrap();
    let old = fs::read(path).unwrap();
    refused(&export(&dir, &["--summary", path]), 2);
    assert_eq!(fs::read(path).unwrap(), old);
}

#[test]
fn replacing_a_distinct_hard_link_leaves_the_nested_include_intact() {
    let dir = project();
    let source = dir.join("params.inc");
    let contents = fs::read(&source).unwrap();
    fs::hard_link(&source, dir.join("deck.cir")).unwrap();
    passed(&export(&dir, &[]));
    assert_eq!(fs::read(&source).unwrap(), contents);
    assert!(
        fs::read_to_string(dir.join("deck.cir"))
            .unwrap()
            .contains("Xload out 0 load")
    );
    #[cfg(any(windows, target_os = "macos"))]
    refused(&export(&dir, &["--summary", "PARAMS.INC"]), 2);
    assert_eq!(fs::read(source).unwrap(), contents);
}

#[test]
fn isolated_export_resolves_nested_files_only_in_declared_directories() {
    let dir = project();
    fs::create_dir(dir.join("src")).unwrap();
    for name in ["bench.rspiceproj", "vendor.inc"] {
        fs::rename(dir.join(name), dir.join("src").join(name)).unwrap();
    }
    let args = ["netlist", "src/bench.rspiceproj", "-o", "deck.cir"];
    let error = refused(&command(&dir, &args), 65);
    assert!(error.to_string().contains("params.inc"));
    assert!(!dir.join("deck.cir").exists());
    passed(&command(&dir, &[&args[..], &["-I", "."]].concat()));
}
