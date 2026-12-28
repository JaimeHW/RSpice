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

fn read_bench(dir: &Path) -> rspice_project::ProjectFile {
    let path = dir.join("bench.rspiceproj");
    rspice_project::decode_project_text(&fs::read_to_string(&path).unwrap(), Some(&path))
        .unwrap()
        .file
}

fn write_bench(dir: &Path, project: &rspice_project::ProjectFile) {
    let text = rspice_project::serialize_project_file(project).unwrap();
    fs::write(dir.join("bench.rspiceproj"), text).unwrap();
}

/// Move the library `user` of the project in `dir` to the folder `lib`
/// beside it.
fn keep_library_in_a_folder(dir: &Path) -> rspice_project::LibraryImage {
    use rspice_project::{LibraryReference, library_folder::write_library_file};
    let mut project = read_bench(dir);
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
    write_bench(dir, &project);
    image
}

/// The load is drawn on two sheets that share coordinates, joined by a port
/// between them. Kept in a folder of its own the library takes the sheets
/// along, so a project that holds nothing but the folder writes the same
/// circuit.
#[test]
fn a_cell_drawn_on_two_sheets_is_the_same_circuit_from_its_library_folder() {
    use rspice_design_model::Point;
    use rspice_design_model::design_management::{
        CrossSheetDiscipline, CrossSheetPortAnchor, CrossSheetPortDefinition,
        CrossSheetPortDirection, CrossSheetPortEndpoint, CrossSheetSignalType,
        MoveBoundaryResolution, MoveSelectionRequest, SchematicSheetFormat, SheetDefinition,
    };
    const LOAD: &str = "user/load/schematic";
    let dir = project();
    let path = dir.join("bench.rspiceproj");
    let mut source = read_json(&path);
    let drawings = &mut source["workspace"]["schematic_buffers"];
    let resistor = |id: u64, name: &str, y: i32| {
        let mut part = drawings["user/top/schematic"]["components"][1].clone();
        part["id"] = id.into();
        part["name"] = name.into();
        part["pos"] = serde_json::json!({"x": 10, "y": y});
        part
    };
    let added = [resistor(20, "R2", 0), resistor(21, "R3", 50)];
    let load = &mut drawings[LOAD];
    let mut add = |list: &str, items: &[Value]| {
        load[list].as_array_mut().unwrap().extend_from_slice(items);
    };
    add("components", &added);
    add(
        "wires",
        &[
            serde_json::json!({"id": 30, "points": [{"x": 240, "y": 0}, {"x": 240, "y": 40}]}),
            serde_json::json!({"id": 31, "points": [{"x": 30, "y": 0}, {"x": 30, "y": 50}]}),
        ],
    );
    add(
        "net_labels",
        &[
            serde_json::json!({"id": 110, "pos": {"x": -10, "y": 0}, "name": "mid", "kind": "local"}),
            serde_json::json!({"id": 111, "pos": {"x": -10, "y": 50}, "name": "mid", "kind": "local"}),
        ],
    );
    fs::write(&path, source.to_string()).unwrap();

    let mut project = read_bench(&dir);
    let moved = vec![20, 21, 31, 110, 111];
    let first_sheet = [10, 11, 12, 30, 100, 101, 102, 103];
    let sheets = &mut *project.workspace.design_management;
    let main = sheets
        .bootstrap_for_cell_view(LOAD, "Main", first_sheet.into_iter().chain(moved.clone()))
        .unwrap();
    let sheets = sheets.sheet_catalog_mut(LOAD).unwrap();
    let bias = sheets
        .create_sheet_with_page_format(
            SheetDefinition {
                name: "Bias".to_owned(),
            },
            Some(main),
            SchematicSheetFormat::default(),
        )
        .unwrap();
    let end = |sheet_id, wire_id, x| CrossSheetPortEndpoint {
        sheet_id,
        anchor: CrossSheetPortAnchor::WirePoint {
            wire_id,
            point: Point::new(x, 0),
        },
    };
    sheets
        .move_selection(MoveSelectionRequest {
            expected_catalog_revision: sheets.revision(),
            object_ids: moved,
            destination_sheet_id: bias,
            boundary_resolution: MoveBoundaryResolution::ExplicitPorts {
                ports: vec![CrossSheetPortDefinition {
                    net_name: "n".to_owned(),
                    first: end(main, 30, 240),
                    second: end(bias, 31, 30),
                    direction: CrossSheetPortDirection::InOut,
                    signal_type: CrossSheetSignalType::Analog,
                    discipline: CrossSheetDiscipline::Electrical,
                }],
            },
        })
        .unwrap();
    write_bench(&dir, &project);

    let deck = |dir: &Path| {
        passed(&export(dir, &[]));
        fs::read_to_string(dir.join("deck.cir")).unwrap()
    };
    let drawn = deck(&dir);
    for part in ["R2 mid n 1k", "R3 mid n 1k"] {
        assert!(drawn.lines().any(|line| line == part), "{part}:\n{drawn}");
    }

    keep_library_in_a_folder(&dir);
    let kept = &read_json(&path)["workspace"]["design_management"]["sheet_catalogs"];
    assert_eq!(kept, &serde_json::json!({}), "the folder holds the sheets");
    assert_eq!(deck(&dir), drawn);
}

#[test]
fn reads_linked_native_library_files_without_changing_them() {
    let dir = project();
    let image = keep_library_in_a_folder(&dir);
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
