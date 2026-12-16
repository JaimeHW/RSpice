mod common;
use std::process::Command;

const SOURCE: &str = "`include \"disciplines.vams\"\nmodule resistor(p,n);\ninout p,n; electrical p,n;\nparameter real R=1000;\nanalog I(p,n) <+ V(p,n)/R;\nendmodule\n";

#[test]
fn exported_lookups_keep_bundle_root_and_local_shadows_or_refuse_the_card() {
    use rspice_design::project_sources::{
        ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
        project_veriloga_bundle_source_key,
    };
    use rspice_simulation::project_veriloga::{
        build_profile::VerilogABuildProfile, source_profile::export_project_veriloga_source,
    };
    let project = rspice_vocabulary::product::ProjectId::new();
    let root = "proj/models/amp.va";
    let setup = "proj/lib/setup.vh";
    let source = "`include \"proj/lib/setup.vh\"\n`include \"gain.vh\"\nmodule amp(y); inout y; electrical y; analog V(y)<+`LOCAL+`REMOTE; endmodule\n";
    let mut profile = VerilogABuildProfile::starter("amp");
    profile.include_paths.push("../lib".into());
    let mut bundle = ProjectSourceBundle::try_new_with_build_profile(
        ProjectSourceOwner::ProjectWide,
        root,
        source,
        [
            ProjectSourceFile::try_new(setup, "`include \"gain.vh\"\n").unwrap(),
            ProjectSourceFile::try_new("proj/lib/gain.vh", "`define REMOTE 2\n").unwrap(),
            ProjectSourceFile::try_new("proj/models/gain.vh", "`define LOCAL 3\n").unwrap(),
            ProjectSourceFile::try_new("profile.toml", profile.to_toml().unwrap()).unwrap(),
        ],
        [
            (root, setup),
            (setup, "proj/lib/gain.vh"),
            (root, "proj/models/gain.vh"),
            (root, "profile.toml"),
        ]
        .map(|(from, to)| ProjectSourceDependency::try_new(from, to).unwrap()),
        Some("profile.toml".to_owned()),
    )
    .unwrap();
    bundle.set_file(Some(std::path::Path::new(root)), None);
    let export = |bundle: &ProjectSourceBundle| {
        let key = project_veriloga_bundle_source_key(project, bundle, "amp").unwrap();
        export_project_veriloga_source(project, bundle, &format!(".veriloga \"{key}\" amp"), "cell")
    };
    let out = export(&bundle).unwrap();
    assert!(
        out.directive.contains("cell/proj/models/amp.va"),
        "{}",
        out.directive
    );
    let dir = common::test_dir("export_shadow");
    for file in out.files {
        let path = dir.join(file.logical_path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file.source).unwrap();
    }
    run_usage(
        &dir,
        [&out.directive, "X1 y amp"],
        "Ry y 0 1k\n.op",
        &[("y", 5.0)],
    );

    for spelling in ["GAIN.VH", "/external/gain.vh", "C:/external/gain.vh"] {
        bundle
            .replace_file_content(root, source.replace("gain.vh", spelling))
            .unwrap();
        let refusal = export(&bundle).unwrap_err();
        assert!(refusal.contains(spelling), "{refusal}");
    }
}

#[test]
fn exported_table_and_noise_lookups_survive_bundle_prefix_shortening() {
    use rspice_design::project_sources::{
        ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
        project_veriloga_bundle_source_key,
    };
    use rspice_simulation::project_veriloga::source_profile::export_project_veriloga_source;
    let project = rspice_vocabulary::product::ProjectId::new();
    let root = "proj/models/amp.va";
    let source = |grid: &str, noise: &str| {
        format!(
            r#"module amp(x,y);
        inout x,y; electrical x,y;
        parameter string path="{grid}";
        analog begin
            I(y)<+V(y)-$table_model(V(x),path,"1L");
            I(y)<+noise_table("{noise}","measured");
        end
    endmodule
    "#
        )
    };
    let grid = "proj/models/curve.tbl";
    let noise = "proj/models/noise.dat";
    let mut bundle = ProjectSourceBundle::try_new(
        ProjectSourceOwner::ProjectWide,
        root,
        source(grid, noise),
        [
            ProjectSourceFile::try_new(grid, "0 0\n2 6\n").unwrap(),
            ProjectSourceFile::try_new(noise, "1 1e-13\n10 1e-12\n").unwrap(),
        ],
        [grid, noise].map(|file| ProjectSourceDependency::try_new(root, file).unwrap()),
    )
    .unwrap();
    bundle.set_file(Some(std::path::Path::new(root)), None);
    let export = |bundle: &ProjectSourceBundle| {
        let key = project_veriloga_bundle_source_key(project, bundle, "amp").unwrap();
        export_project_veriloga_source(
            project,
            bundle,
            &format!(".veriloga \"{key}\" gain"),
            "cell",
        )
    };
    for (grid_path, noise_path, expected, dir_name) in [
        (
            grid,
            "noise.dat",
            "cell/proj/models/amp.va",
            "export_root_table",
        ),
        (
            "curve.tbl",
            noise,
            "cell/proj/models/amp.va",
            "export_root_noise",
        ),
        ("curve.tbl", "noise.dat", "cell/amp.va", "export_local_data"),
    ] {
        bundle
            .replace_file_content(root, source(grid_path, noise_path))
            .unwrap();
        let out = export(&bundle).unwrap();
        assert_eq!(out.files.len(), 3);
        assert!(
            out.files.iter().any(|file| file.logical_path == expected),
            "{out:?}"
        );
        let dir = common::test_dir(dir_name);
        for file in out.files {
            let path = dir.join(file.logical_path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, file.source).unwrap();
        }
        run_usage(
            &dir,
            [&out.directive, "X1 x y gain"],
            "Vx x 0 1\n.op",
            &[("y", 3.)],
        );
    }
    for (grid_path, noise_path, wrong) in [
        ("CURVE.tbl", "noise.dat", "CURVE.tbl"),
        ("curve.tbl", "NOISE.dat", "NOISE.dat"),
    ] {
        bundle
            .replace_file_content(root, source(grid_path, noise_path))
            .unwrap();
        let refusal = export(&bundle).unwrap_err();
        assert!(refusal.contains(wrong), "{refusal}");
    }
}

#[test]
fn saved_project_profiles_survive_relocation_worker_compile_and_source_export() {
    use rspice_design::project_sources::{
        ProjectSourceBundle, ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
        project_veriloga_bundle_alias, project_veriloga_bundle_source_key,
    };
    use rspice_simulation::project_veriloga::{
        build_profile::VerilogABuildProfile,
        compile_project_bundle_source_against,
        source_profile::{
            export_project_veriloga_source, survey_veriloga_bundle, survey_veriloga_import,
        },
        worker::{WorkerCompileRequest, WorkerCompileTarget},
    };
    use rspice_veriloga::VirtualSourceFile;

    let project = rspice_vocabulary::product::ProjectId::new();
    let root = "models/amp.va";
    let source = r#"module spare; endmodule
`ifndef __VAMS_COMPACT_MODELING__
`include "../common/setup.vh"
module dut(y); inout y; electrical y; analog V(y)<+(`OFFSET)+`LEVEL; endmodule
`else
module dut(y); inout y; electrical y; analog V(y)<+9; endmodule
`endif
"#;
    let mut profile = VerilogABuildProfile::starter("dut");
    profile.include_paths.push("headers".to_owned());
    profile
        .preprocessor
        .undefines
        .push("__VAMS_COMPACT_MODELING__".to_owned());
    profile
        .preprocessor
        .defines
        .insert("OFFSET".to_owned(), "1 + 1".to_owned());
    let setup = "common/setup.vh";
    let nested = "headers/level.vh";
    let files = [
        (root, source),
        (setup, "`include \"level.vh\"\n"),
        (nested, "`define LEVEL 0\n"),
    ];
    let initial = survey_veriloga_import(
        root,
        files.map(|(path, text)| VirtualSourceFile::new(path, text)),
        &profile,
    )
    .unwrap();
    assert_eq!(initial.tops[1].name, "dut");
    assert_eq!(initial.tops[1].ports, ["y"]);
    let bundle = || {
        ProjectSourceBundle::try_new_with_build_profile(
            ProjectSourceOwner::ProjectWide,
            root,
            source,
            [
                ProjectSourceFile::try_new(setup, files[1].1).unwrap(),
                ProjectSourceFile::try_new(nested, files[2].1).unwrap(),
                ProjectSourceFile::try_new("build.toml", profile.to_toml().unwrap()).unwrap(),
            ],
            [(root, setup), (setup, nested), (root, "build.toml")]
                .map(|(from, to)| ProjectSourceDependency::try_new(from, to).unwrap()),
            Some("build.toml".to_owned()),
        )
        .unwrap()
    };
    let dir = common::test_dir("project_profile");
    let moved = dir.join("reopened project");
    std::fs::create_dir_all(&moved).unwrap();
    let mut first = bundle();
    let mut second = bundle();
    second
        .replace_file_content(nested, "`define LEVEL 7\n".to_owned())
        .unwrap();
    let card = |bundle: &ProjectSourceBundle| {
        let key = project_veriloga_bundle_source_key(project, bundle, "dut").unwrap();
        let alias = project_veriloga_bundle_alias(bundle, "dut").unwrap();
        (
            rspice_simulation::netlist_preparation::project_veriloga_directive(&key, &alias),
            alias,
        )
    };
    let (original, _) = card(&first);
    let mut last_digest = None;
    for level in [0, 3] {
        if level != 0 {
            first
                .replace_file_content(nested, format!("`define LEVEL {level}\n"))
                .unwrap();
            assert!(export_project_veriloga_source(project, &first, &original, "stale").is_err());
        }
        let local =
            compile_project_bundle_source_against(&first, Some("dut"), None, Default::default())
                .unwrap();
        assert_ne!(last_digest.as_ref(), Some(&local.model.source_digest));
        last_digest = Some(local.model.source_digest.clone());
        std::fs::write(dir.join("source.json"), serde_json::to_vec(&first).unwrap()).unwrap();
        std::fs::copy(dir.join("source.json"), moved.join("source.json")).unwrap();
        let reopened: ProjectSourceBundle =
            serde_json::from_slice(&std::fs::read(moved.join("source.json")).unwrap()).unwrap();
        assert_eq!(reopened, first);
        assert_eq!(survey_veriloga_bundle(&reopened).unwrap(), initial);
        let worker = WorkerCompileRequest::try_new(&reopened, Some("dut"))
            .unwrap()
            .compile(WorkerCompileTarget::Bytecode)
            .unwrap();
        assert_eq!(worker.report.model.source_digest, local.model.source_digest);
        assert_eq!(
            worker.report.canonical_ir.mir_digest,
            local.canonical_ir.mir_digest
        );
        let export = |bundle: &ProjectSourceBundle, name: &str| {
            let (line, alias) = card(bundle);
            let out = export_project_veriloga_source(project, bundle, &line, name).unwrap();
            assert_eq!(out.files.len(), 3);
            for file in out.files {
                let path = moved.join(file.logical_path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, file.source).unwrap();
            }
            (out.directive, alias)
        };
        let (a, alias_a) = export(&reopened, "first cell");
        let (b, alias_b) = export(&second, "second cell");
        run_usage(
            &moved,
            [&a, &b],
            &format!("X1 a {alias_a}\nX2 b {alias_b}\nRa a 0 1k\nRb b 0 1k\n.op"),
            &[("a", 2.0 + f64::from(level)), ("b", 9.0)],
        );
    }
    profile
        .preprocessor
        .defines
        .insert("UNUSED".to_owned(), "\"can't\"".to_owned());
    first
        .replace_file_content("build.toml", profile.to_toml().unwrap())
        .unwrap();
    let error =
        export_project_veriloga_source(project, &first, &card(&first).0, "bad").unwrap_err();
    assert!(error.contains("losslessly"), "{error}");
}

#[test]
fn native_qualification_constructs_the_selected_module_with_defaults() {
    let dir = common::test_dir("compile_va_backend");
    let source = "`include \"dut.vh\"\nmodule unused; endmodule\n";
    let header = dir.join("dut.vh");
    std::fs::write(dir.join("device.va"), source).unwrap();
    let invoke = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args([
                "--error-format",
                "json",
                "compile-va",
                "device.va",
                "--module",
                "selected",
                "-o",
                "result.json",
            ])
            .args(flags)
            .output()
            .unwrap()
    };
    let output = dir.join("result.json");
    std::fs::write(&header, "module selected(p,n); inout p,n; electrical p,n;\nanalog I(p,n)<+ddt(absdelay(V(p,n),0.25));\nendmodule\n").unwrap();
    let ordinary = invoke(&[]);
    common::passed(&ordinary);
    assert!(String::from_utf8_lossy(&ordinary.stdout).contains("Front-end compilation successful"));
    assert!(
        common::read_json(&output)
            .get("qualified_backend")
            .is_none()
    );
    let qualified = invoke(&["--backend", "native"]);
    if rspice_veriloga::device::VerilogADevice::RUNTIME_BACKEND
        != rspice_veriloga::device::RuntimeBackend::NativeJit
    {
        assert!(!qualified.status.success());
        assert!(String::from_utf8_lossy(&qualified.stderr).contains("unavailable"));
        return;
    }
    common::passed(&qualified);
    assert!(String::from_utf8_lossy(&qualified.stdout).contains("Native backend qualified"));
    let json = common::read_json(&output);
    assert_eq!(json["model"], "selected");
    assert_eq!(json["qualified_backend"], "native");

    // A legal declaration can still have an invalid default instance.
    let invalid = "module selected(p,n); inout p,n; electrical p,n;\nparameter real lower=2.0;\nparameter real value=1.0 from [lower:inf);\nanalog I(p,n)<+value*V(p,n);\nendmodule\n";
    std::fs::write(&header, invalid).unwrap();
    common::passed(&invoke(&[]));
    let before = std::fs::read(&output).unwrap();
    let refused = invoke(&["--quiet", "--backend", "native"]);
    assert!(!refused.status.success());
    assert!(refused.stdout.is_empty());
    assert_eq!(std::fs::read(&output).unwrap(), before);
    let fault: serde_json::Value = serde_json::from_slice(&refused.stderr).unwrap();
    let diagnostic = &fault["error"]["diagnostics"][0];
    assert_eq!(diagnostic["phase"], "BackendQualification", "{fault}");
    assert_eq!(diagnostic["line"], 3, "{fault}");
    assert!(diagnostic["path"].as_str().unwrap().ends_with("dut.vh"));
    let message = diagnostic["message"].as_str().unwrap();
    for part in ["selected", "value", "lower=2"] {
        assert!(message.contains(part), "{message}");
    }
    let start = diagnostic["byte_start"].as_u64().unwrap() as usize;
    let end = diagnostic["byte_end"].as_u64().unwrap() as usize;
    assert!(invalid[start..end].contains("value"), "{fault}");
}

#[test]
fn root_line_admission_precedes_decoding_and_does_not_publish() {
    let dir = common::test_dir("line_admission_before_decoding");
    let config = dir.join("config.toml");
    let input = dir.join("model.va");
    let result = dir.join("model.json");
    std::fs::write(&config, "[resources]\nmax_netlist_lines=1\n").unwrap();
    let mut bytes = b"// first\n// second\n".to_vec();
    bytes.extend(vec![b'x'; 65536]);
    bytes.push(0xff);
    std::fs::write(&input, bytes).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "--config"])
        .arg(&config)
        .arg("compile-va")
        .arg(&input)
        .arg("-o")
        .arg(&result)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(75), "{output:?}");
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["resource"], "netlist_lines", "{error}");
    assert_eq!(error["error"]["limit"], 1);
    assert!(error["error"]["requested"].as_u64().unwrap() > 1);
    assert!(!result.exists());
}

#[test]
fn interface_output_cannot_replace_the_source_or_its_includes() {
    let dir = common::test_dir("source_collision");
    let input = dir.join("model.va");
    let include = dir.join("value.vams");
    let source = format!(
        "`include \"value.vams\"\n{}",
        SOURCE.replace("R=1000", "R=`VALUE")
    );
    let included = "`define VALUE 42\n";
    std::fs::write(&input, &source).unwrap();
    std::fs::write(&include, included).unwrap();
    std::fs::create_dir(dir.join("child")).unwrap();
    let destinations = [
        input.clone(),
        include.clone(),
        dir.join("child/../model.va"),
        #[cfg(windows)]
        dir.join("MODEL.VA"),
    ];
    for destination in destinations {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "--error-format", "json", "compile-va"])
            .arg(&input)
            .arg("-o")
            .arg(&destination)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{destination:?}: {output:?}");
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("source"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&input).unwrap(), source);
        assert_eq!(std::fs::read_to_string(&include).unwrap(), included);
    }
    // An ordinary existing summary remains replaceable.
    let summary = dir.join("model.json");
    std::fs::write(&summary, "old summary").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "compile-va"])
        .arg(&input)
        .arg("-o")
        .arg(&summary)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(common::read_json(&summary)["model"], "resistor");
}

#[test]
fn source_admission_preserves_typed_resource_failures() {
    for (setting, resource) in [
        ("max_netlist_bytes", "netlist_bytes"),
        ("max_netlist_lines", "netlist_lines"),
        ("max_dependency_source_bytes", "dependency_source_bytes"),
        ("max_expanded_source_bytes", "expanded_source_bytes"),
        ("max_include_depth", "include_depth"),
    ] {
        let dir = common::test_dir(setting);
        let config = dir.join("config.toml");
        let input = dir.join("model.va");
        let result = dir.join("model.json");
        std::fs::write(&config, format!("[resources]\n{setting}=1\n")).unwrap();
        std::fs::write(&input, SOURCE).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "--error-format", "json", "--config"])
            .arg(&config)
            .arg("compile-va")
            .arg(&input)
            .arg("-o")
            .arg(&result)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{setting}: {output:?}");
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["resource"], resource, "{error}");
        assert_eq!(error["error"]["limit"], 1);
        assert!(error["error"]["path"].is_string(), "{error}");
        assert!(!result.exists());
    }
}

#[test]
fn interval_set_summary_preserves_every_clause_and_dependent_endpoint() {
    let dir = common::test_dir("interval_summary");
    let input = dir.join("bands.va");
    let result = dir.join("bands.json");
    std::fs::write(
        &input,
        SOURCE.replace(
            "R=1000;",
            "top=4; parameter real R=1 from [0:1] from [3:top+1) exclude (3.5:4] exclude 0;",
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("compile-va")
        .arg(&input)
        .arg("--detailed")
        .arg("-o")
        .arg(&result)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(
        printed.contains("from [0:1] from [3:top+1) exclude (3.5:4] exclude 0"),
        "{printed}"
    );
    let json = common::read_json(&result);
    assert_eq!(json["schema_version"], 4);
    let range = &json["parameters"][1];
    assert_eq!(range["intervals"].as_array().unwrap().len(), 3);
    assert_eq!(range["intervals"][1]["upper"]["Expression"], "top+1");
    assert_eq!(range["intervals"][1]["upper_exclusive"], true);
    assert_eq!(range["intervals"][2]["excluded"], true);
    assert_eq!(range["exclude"], serde_json::json!([0.0]));
}

#[test]
fn module_selection_quiet_and_versioned_interface_work_together() {
    let dir = common::test_dir("selection");
    let input = dir.join("models.va");
    let result = dir.join("selected.json");
    std::fs::write(
        &input,
        format!(
            "{SOURCE}\n{}",
            SOURCE.replace("module resistor", "module second")
        ),
    )
    .unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "compile-va"])
            .arg(&input)
            .args(args)
            .arg("-o")
            .arg(&result)
            .output()
            .unwrap()
    };
    for args in [&[][..], &["--module", "missing"][..]] {
        let output = invoke(args);
        assert!(!output.status.success(), "{output:?}");
        assert!(!result.exists());
    }
    let output = invoke(&["--module", "second", "--detailed", "--show-usage"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let json = common::read_json(&result);
    assert_eq!(json["model"], "second");
    assert_eq!(json["schema"], "rspice.compile_va");
    // Version 3: each header port's direction, discipline and domain.
    assert_eq!(json["schema_version"], 3);
    assert_eq!(
        json["ports"],
        serde_json::json!([
            {"name": "p", "direction": "inout", "discipline": "electrical",
             "domain": "continuous", "msb": null, "lsb": null},
            {"name": "n", "direction": "inout", "discipline": "electrical",
             "domain": "continuous", "msb": null, "lsb": null},
        ])
    );
    assert!(json["run_id"].is_string());
    assert_eq!(json["tool"]["name"], "rspice");
}

/// A mixed module's digital ports are logic, though the netlist connects
/// them through converters.
#[test]
fn a_mixed_module_names_each_port_as_declared() {
    let dir = common::test_dir("mixed_ports");
    let input = dir.join("mixed.vams");
    let result = dir.join("mixed.json");
    std::fs::write(
        &input,
        "`include \"disciplines.vams\"\nmodule mixed(a, c, q);\n  input a; electrical a;\n  \
         input c; wire c;\n  output q; reg q;\n  initial q = 0;\n  \
         always @(posedge c) q = !q;\n  always @(cross(V(a) - 0.5, +1)) q = 1;\nendmodule\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "compile-va"])
        .arg(&input)
        .arg("-o")
        .arg(&result)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let ports = common::read_json(&result)["ports"].clone();
    let described = ports
        .as_array()
        .unwrap()
        .iter()
        .map(|port| {
            format!(
                "{} {} {} {}",
                port["name"].as_str().unwrap(),
                port["direction"].as_str().unwrap(),
                port["discipline"].as_str().unwrap(),
                port["domain"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        described,
        [
            "a input electrical continuous",
            "c input logic discrete",
            "q output logic discrete"
        ]
    );
}

#[test]
fn including_source_directory_precedes_cli_and_config_paths() {
    let dir = common::test_dir("include_precedence");
    let local = dir.join("local");
    let extra = dir.join("extra");
    std::fs::create_dir(&local).unwrap();
    std::fs::create_dir(&extra).unwrap();
    std::fs::write(local.join("value.vams"), "`define RESISTANCE 42\n").unwrap();
    std::fs::write(extra.join("value.vams"), "`define RESISTANCE 999\n").unwrap();
    let input = local.join("model.va");
    std::fs::write(
        &input,
        format!(
            "`include \"value.vams\"\n{}",
            SOURCE.replace("R=1000", "R=`RESISTANCE")
        ),
    )
    .unwrap();
    let result = dir.join("model.json");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "compile-va"])
        .arg(&input)
        .arg("-I")
        .arg(&extra)
        .arg("-o")
        .arg(&result)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(common::read_json(&result)["parameters"][0]["default"], 42.0);
}

/// `-D NAME[=VALUE]` and `-U NAME` reach the preprocessor, as a project's
/// build-settings defines and undefines do. The command once had neither.
#[test]
fn defines_and_undefines_reach_the_preprocessor() {
    let dir = common::test_dir("defines");
    let input = dir.join("model.va");
    std::fs::write(
        &input,
        SOURCE.replace(
            "parameter real R=1000;",
            "`ifdef FAST\nparameter real R=`FAST;\n`else\nparameter real R=1000;\n`endif\n\
             `ifdef __VAMS_ENABLE__\nparameter real AMS=1;\n`else\nparameter real AMS=0;\n`endif",
        ),
    )
    .unwrap();
    let result = dir.join("model.json");
    let defaults = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "--error-format", "json", "compile-va"])
            .arg(&input)
            .args(args)
            .arg("-o")
            .arg(&result)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        let json = common::read_json(&result);
        let parameters = json["parameters"].as_array().unwrap();
        (
            parameters[0]["default"].clone(),
            parameters[1]["default"].clone(),
        )
    };
    assert_eq!(defaults(&[]), (1000.0.into(), 1.0.into()));
    assert_eq!(defaults(&["-D", "FAST=42"]), (42.0.into(), 1.0.into()));
    assert_eq!(
        defaults(&["--define", "FAST=7", "-U", "__VAMS_ENABLE__"]),
        (7.0.into(), 0.0.into())
    );
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "compile-va"])
        .arg(&input)
        .args(["-D", "1BAD=2"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("-D '1BAD' does not name a preprocessor macro"),
        "{error}"
    );
}

#[test]
fn source_io_failures_keep_their_exit_category_and_path() {
    let dir = common::test_dir("source_io");
    let invalid = dir.join("invalid.va");
    let directory = dir.join("directory.va");
    let missing = dir.join("missing.va");
    let result = dir.join("model.json");
    std::fs::write(&invalid, [0xff, 0xfe]).unwrap();
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(&result, "previous interface").unwrap();
    for (path, exit, code) in [
        (&missing, 66, "input_not_found"),
        (&invalid, 74, "input_read_error"),
        (&directory, 74, "input_read_error"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--quiet", "--error-format", "json", "compile-va"])
            .arg(path)
            .arg("-o")
            .arg(&result)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(exit), "{path:?}: {output:?}");
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], code, "{error}");
        assert_eq!(error["error"]["path"], path.to_str().unwrap());
        if path == &invalid {
            let cause = String::from_utf8(std::fs::read(path).unwrap()).unwrap_err();
            assert!(
                error["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(&cause.to_string()),
                "{error}"
            );
            let text = Command::new(env!("CARGO_BIN_EXE_rspice"))
                .args(["--quiet", "compile-va"])
                .arg(path)
                .output()
                .unwrap();
            assert_eq!(text.status.code(), Some(74));
            assert!(
                String::from_utf8(text.stderr)
                    .unwrap()
                    .contains(&cause.to_string())
            );
        }
        assert_eq!(
            std::fs::read_to_string(&result).unwrap(),
            "previous interface"
        );
    }
}

#[test]
fn include_read_failures_identify_the_include_and_preserve_existing_output() {
    let dir = common::test_dir("include_io");
    let root = dir.join("model.va");
    let include = dir.join("value.vams");
    let result = dir.join("model.json");
    std::fs::write(&root, format!("`include \"value.vams\"\n{SOURCE}")).unwrap();
    std::fs::write(&include, [0xff, 0xfe]).unwrap();
    std::fs::write(&result, "previous interface").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "compile-va"])
        .arg(root)
        .arg("-o")
        .arg(&result)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(74), "{output:?}");
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "input_read_error", "{error}");
    assert_eq!(
        std::path::Path::new(error["error"]["path"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        include.canonicalize().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(result).unwrap(),
        "previous interface"
    );
}

#[cfg(windows)]
#[test]
fn an_exclusively_open_source_is_an_io_failure() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = common::test_dir("source_sharing");
    let root = dir.join("model.va");
    std::fs::write(&root, SOURCE).unwrap();
    let _held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&root)
        .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "compile-va"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(74), "{output:?}");
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "input_read_error", "{error}");
    assert_eq!(error["error"]["path"], root.to_str().unwrap());
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&std::io::Error::from_raw_os_error(32).to_string()),
        "the sharing violation must remain visible: {error}"
    );
}

#[test]
fn usage_and_native_qualification_preserve_the_limexp_equation() {
    let dir = common::test_dir("limexp_usage");
    let source = "module diode(p,y); inout p,y; electrical p,y; analog I(y)<+-limexp(V(p))/exp(81.0); endmodule";
    let mut flags = Vec::new();
    if rspice_veriloga::device::VerilogADevice::RUNTIME_BACKEND
        == rspice_veriloga::device::RuntimeBackend::NativeJit
    {
        flags.extend(["--backend", "native"]);
    }
    for (mode, expected) in [("strict", 1.0), ("legacy", 2.0 / std::f64::consts::E)] {
        if mode == "legacy" {
            flags.extend(["--limexp", "legacy"]);
        }
        let text = compile_usage(&dir, source, &flags);
        let json = common::read_json(&dir.join("device.json"));
        assert_eq!(json["limexp"], mode);
        let option = text
            .lines()
            .find(|line| line.starts_with("  .options limexp="))
            .unwrap()
            .trim();
        assert_eq!(option, format!(".options limexp={mode}"));
        let cards = usage_cards(&text);
        run_usage(
            &dir,
            cards,
            &format!("{option}\nVdrive p 0 81\nRload y 0 1\n.op"),
            &[("y", expected)],
        );
    }
}

#[test]
fn usage_examples_run_with_nested_paths_and_explicit_module_selection() {
    // A `-D` macro reaches the printed source line as `define=`, so the
    // example runs the model that was compiled: HALF halves the conductance.
    for (selected, define) in [(None, None), (Some("second"), None), (None, Some("HALF"))] {
        let dir = common::test_dir("usage_example");
        let models = dir.join("vendor library/nested");
        let examples = dir.join("examples");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::create_dir(&examples).unwrap();
        let source = match selected {
            None if define.is_some() => SOURCE.replace(
                "analog I(p,n) <+ V(p,n)/R;",
                "`ifdef HALF\nanalog I(p,n) <+ 0.5*V(p,n)/R;\n`else\nanalog I(p,n) <+ V(p,n)/R;\n`endif",
            ),
            None => SOURCE.to_owned(),
            Some(_) => format!(
                "{SOURCE}\n{}",
                SOURCE
                    .replace("module resistor", "module second")
                    .replace("R=1000", "R=2000")
            ),
        };
        std::fs::write(models.join("two terminal model.va"), source).unwrap();
        let mut compile = Command::new(env!("CARGO_BIN_EXE_rspice"));
        compile.current_dir(&dir).args([
            "compile-va",
            "vendor library/nested/two terminal model.va",
            "--show-usage",
        ]);
        if let Some(module) = selected {
            compile.args(["--module", module]);
        }
        if let Some(define) = define {
            compile.args(["-D", define]);
        }
        let output = compile.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let expected = if selected.is_some() || define.is_some() {
            1.0 / 3.0
        } else {
            0.5
        };
        run_usage(
            &examples,
            usage_cards(&text),
            "Vdrive p 0 1\nRload n 0 1k\n.op",
            &[("n", expected)],
        );
    }
}

fn compile_usage(dir: &std::path::Path, source: &str, flags: &[&str]) -> String {
    std::fs::write(dir.join("device.va"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args([
            "compile-va",
            "device.va",
            "--show-usage",
            "-o",
            "device.json",
        ])
        .args(flags)
        .output()
        .unwrap();
    common::passed(&output);
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn compile_usage_preserves_explicit_discipline_resolution() {
    let dir = common::test_dir("discipline_resolution");
    for mode in ["basic", "detail"] {
        let display = compile_usage(&dir, SOURCE, &["--discipline-resolution", mode]);
        let [card, _] = usage_cards(&display);
        assert!(
            card.contains(&format!("discipline_resolution={mode}")),
            "{card}"
        );
    }
}

fn usage_cards(text: &str) -> [&str; 2] {
    text.lines()
        .filter(|line| line.starts_with("  .va ") || line.starts_with("  X1 "))
        .map(str::trim)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap_or_else(|_| panic!("expected exactly one source and one instance in {text}"))
}

/// Run the printed source and instance unchanged, then check the final
/// voltages by signal name for either a DC or a transient analysis.
fn run_usage(dir: &std::path::Path, cards: [&str; 2], circuit: &str, expected: &[(&str, f64)]) {
    run_usage_with_flags(dir, cards, circuit, expected, &[]);
}

fn run_usage_with_flags(
    dir: &std::path::Path,
    cards: [&str; 2],
    circuit: &str,
    expected: &[(&str, f64)],
    flags: &[&str],
) {
    let deck = format!(
        "* printed usage example\n{}\n{circuit}\n.end\n",
        cards.join("\n")
    );
    std::fs::write(dir.join("example.sp"), &deck).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(dir)
        .args([
            "--quiet",
            "run",
            "example.sp",
            "-f",
            "json",
            "-o",
            "result.json",
            "--no-store",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{deck}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document = common::read_json(&dir.join("result.json"));
    let signals = document["signals"].as_array().unwrap();
    for &(signal, value) in expected {
        let name = if signal.starts_with("i(") {
            signal.to_owned()
        } else {
            format!("v({signal})")
        };
        let samples = &signals
            .iter()
            .find(|signal| signal["descriptor"]["canonicalName"] == name)
            .unwrap_or_else(|| panic!("missing {name} in {document}"))["values"]["samples"];
        let actual = samples
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .as_f64()
            .unwrap();
        assert!(
            (actual - value).abs() < 1e-8,
            "{deck}\n{name} = {actual}, expected {value}"
        );
    }
}

#[test]
fn usage_records_ordered_roots_and_run_accepts_the_same_flags() {
    let dir = common::test_dir("usage_headers");
    for path in ["first dir", "project/include", "replay"] {
        std::fs::create_dir_all(dir.join(path)).unwrap();
    }
    std::fs::write(
        dir.join("project/settings.toml"),
        "[paths]\nveriloga_includes = ['include']\n",
    )
    .unwrap();
    std::fs::write(dir.join("first dir/gain.vh"), "`define ADD 1\n").unwrap();
    std::fs::write(dir.join("project/include/gain.vh"), "`define ADD 10\n").unwrap();
    std::fs::write(
        dir.join("project/include/params.vh"),
        "`include \"nested.vh\"\n",
    )
    .unwrap();
    let nested = dir.join("project/include/nested.vh");
    std::fs::write(
        dir.join("project/complete.toml"),
        "[paths]\nveriloga_includes = ['../first dir', 'include']\n",
    )
    .unwrap();
    let source = "`include \"gain.vh\"\n`include \"params.vh\"\nmodule test_gain(y,n); inout y,n; electrical y,n; analog I(y,n)<+(`ADD+`VALUE)*V(y,n); endmodule\n";
    let replay = dir.join("replay");
    let circuit = "Vdrive y 0 1\nVsense n 0 0\n.op";
    for (compile_flags, run_flags) in [
        (
            &["-I", "first dir", "--config", "project/settings.toml"][..],
            &["-I", "../first dir", "--config", "../project/settings.toml"][..],
        ),
        (
            &["--config", "project/complete.toml"][..],
            &["--config", "../project/complete.toml"][..],
        ),
    ] {
        std::fs::write(&nested, "`define VALUE 2\n").unwrap();
        let text = compile_usage(&dir, source, compile_flags);
        let cards = usage_cards(&text);
        assert_eq!(cards[0].matches(" incdir=").count(), 2, "{text}");
        run_usage_with_flags(
            &replay,
            [".va ../device.va", cards[1]],
            circuit,
            &[("i(vsense)", 3.0)],
            run_flags,
        );
        run_usage(&replay, cards, circuit, &[("i(vsense)", 3.0)]);
        std::fs::write(&nested, "`define VALUE 4\n").unwrap();
        run_usage(&replay, cards, circuit, &[("i(vsense)", 5.0)]);
    }

    std::fs::write(
        &nested,
        "// entered via params.vh\n`include \"absent.vh\"\n",
    )
    .unwrap();
    let refused = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(&dir)
        .args([
            "--quiet",
            "--error-format",
            "json",
            "compile-va",
            "device.va",
            "-I",
            "first dir",
            "--config",
            "project/settings.toml",
        ])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let error: serde_json::Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(error["error"]["line"], 2, "{error}");
    assert!(
        error["error"]["path"]
            .as_str()
            .unwrap()
            .ends_with("nested.vh"),
        "{error}"
    );
    let message = error["error"]["message"].as_str().unwrap();
    let (chain, searched) = message.split_once("Searched:").unwrap();
    for fragment in ["device.va", "params.vh", "nested.vh", "absent.vh"] {
        assert!(chain.contains(fragment), "{message}");
    }
    assert!(
        searched.contains("first dir") && searched.contains("built-in headers"),
        "{message}"
    );
}

#[test]
fn usage_carries_macro_removals_and_quoted_definitions_into_a_fresh_run() {
    let dir = common::test_dir("usage_profile");
    let source = r#"module variant(y); inout y; electrical y;
`ifdef __VAMS_COMPACT_MODELING__
        analog V(y)<+9;
`else
        parameter string label=`LABEL;
        analog V(y)<+(label=="low bias"?(`GAIN):0);
`endif
        endmodule"#;
    let text = compile_usage(
        &dir,
        source,
        &[
            "-U",
            "__VAMS_COMPACT_MODELING__",
            "-D",
            "LABEL=\"low bias\"",
            "-D",
            "GAIN=1 + 1",
        ],
    );
    let cards = usage_cards(&text);
    assert!(cards[0].contains("undef=__VAMS_COMPACT_MODELING__"));
    run_usage(&dir, cards, "Ry y 0 1k\n.op", &[("y", 2.0)]);

    // A value containing both quote styles cannot be a single deck field.
    // Compiling without asking for an example remains possible.
    let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
    command
        .current_dir(&dir)
        .args(["compile-va", "device.va", "-D", "LABEL=\"can't quote\""]);
    common::passed(&command.output().unwrap());
    let refused = command.arg("--show-usage").output().unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("losslessly"));
}

#[test]
fn usage_drives_discrete_bus_bits_in_declared_order() {
    for [left, middle, right] in [[2, 1, 0], [0, 1, 2], [7, 6, 5]] {
        let dir = common::test_dir("usage_bus");
        // Rotate 100 to 001. Reversing both buses also changes the answer.
        let text = compile_usage(
            &dir,
            &format!(
                "module dut(input [{left}:{right}] d, output [{left}:{right}] q);
             assign q={{d[{middle}],d[{right}],d[{left}]}};
             endmodule"
            ),
            &[],
        );
        let cards = usage_cards(&text);
        assert_eq!(
            cards[1],
            format!("X1 d_{left} d_{middle} d_{right} q_{left} q_{middle} q_{right} dut")
        );
        let interface = common::read_json(&dir.join("device.json"));
        assert_eq!(interface["terminals"], serde_json::json!(["d", "q"]));
        assert_eq!(interface["ports"][0]["msb"], left);
        assert_eq!(interface["ports"][0]["lsb"], right);
        let circuit = format!(
            ".param vcc=1.8\nVa d_{left} 0 1.8\nVb d_{middle} 0 0\nVc d_{right} 0 0\n\
             Ra q_{left} 0 1k\nRb q_{middle} 0 1k\nRc q_{right} 0 1k\n.tran 0.1n 10n"
        );
        // The default 20 ohm D/A driver supplies a 1 kohm load.
        run_usage(
            &dir,
            cards,
            &circuit,
            &[
                (&format!("q_{left}"), 0.0),
                (&format!("q_{middle}"), 0.0),
                (&format!("q_{right}"), 1.8 * 1000.0 / 1020.0),
            ],
        );
    }
}

#[test]
fn ramp_history_and_clocked_samples_match_physical_time() {
    let dir = common::test_dir("ramp_history");
    let model = |body: &str| {
        format!(
            "`timescale 1ns/1ps\n`include \"disciplines.vams\"\nmodule dut(a,y); inout a,y; electrical a,y;\n{body}\nendmodule\n"
        )
    };
    let run = |options: &str| {
        let deck = format!(
            "* 1 V/ns ramp\n{options}\n.va device.vams module=dut\nX1 a y dut\nV1 a 0 pwl(0 0 12n 12)\nR1 y 0 1k\n.tran 20p 10n 0 20p\n.end\n"
        );
        std::fs::write(dir.join("probe.cir"), deck).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args([
                "--quiet",
                "run",
                "probe.cir",
                "-f",
                "csv",
                "-o",
                "probe.csv",
                "--no-store",
            ])
            .output()
            .unwrap();
        common::passed(&output);
        let csv = std::fs::read_to_string(dir.join("probe.csv")).unwrap();
        let time = common::csv_column(&csv, "time");
        let volts = common::csv_column(&csv, "V(Y)");
        assert_eq!(time.len(), volts.len());
        assert!(time.iter().chain(&volts).all(|v| v.is_finite()));
        assert!((time.last().unwrap() - 10e-9).abs() < 1e-18);
        time.into_iter().zip(volts).collect::<Vec<_>>()
    };
    let path = dir.join("device.vams");
    std::fs::write(&path, model("analog V(y)<+ddt(ddt(V(a)*V(a)))*1e-18;")).unwrap();
    for options in ["", ".options method=trap", ".options method=gear"] {
        for (time, volts) in run(options).into_iter().filter(|(t, _)| *t > 9e-9) {
            assert!(
                (volts - 2.).abs() < 1e-3,
                "{options} at {time:e} s: {volts} V"
            );
        }
    }
    std::fs::write(path,model("reg clk; initial clk=0; always #2 clk=~clk; real hold;\nanalog begin @(posedge clk) hold=V(a); V(y)<+hold; end")).unwrap();
    let held = run("");
    for (ns, expected) in [(3., 2.), (5., 2.), (7., 6.), (9., 6.)] {
        let &(time, volts) = held.iter().rev().find(|(t, _)| *t <= ns * 1e-9).unwrap();
        assert!((time - ns * 1e-9).abs() <= 21e-12);
        assert!((volts - expected).abs() < 1e-6, "at {time:e} s: {volts} V");
    }
}

#[test]
fn two_input_table_interpolates_both_independent_drive_voltages() {
    let dir = common::test_dir("two_input_table");
    std::fs::write(dir.join("grid.tbl"), "1 1 1\n1 2 2\n2 1 2\n2 2 4\n").unwrap();
    let text = compile_usage(
        &dir,
        r#"module dut(a,b,y); inout a,b,y; electrical a,b,y;
        analog V(y)<+$table_model(V(a),V(b),"grid.tbl","1,1"); endmodule"#,
        &[],
    );
    run_usage(
        &dir,
        usage_cards(&text),
        "Va a 0 1.25\nVb b 0 1.5\nRy y 0 1k\n.op",
        &[("y", 1.875)],
    );
}

#[test]
fn laplace_accepts_the_fourth_operand_in_a_usage_deck() {
    let dir = common::test_dir("laplace_tolerance");
    let text = compile_usage(
        &dir,
        "module dut(a,y); inout a,y; electrical a,y; analog V(y)<+laplace_nd(V(a),'{1},'{1,1},1n); endmodule",
        &[],
    );
    run_usage(
        &dir,
        usage_cards(&text),
        "Va a 0 1.25\nRy y 0 1k\n.op",
        &[("y", 1.25)],
    );
}

#[test]
fn usage_keeps_case_distinct_pins_on_separate_spice_nodes() {
    let dir = common::test_dir("usage_case");
    let text = compile_usage(
        &dir,
        "module dut(d,D,q); inout d,D,q; electrical d,D,q; analog V(q)<+V(d,D); endmodule",
        &[],
    );
    let cards = usage_cards(&text);
    assert_eq!(cards[1], "X1 d D_2 q dut");
    run_usage(
        &dir,
        cards,
        "V1 d 0 1\nV2 D_2 0 0.25\nR1 q 0 1k\n.op",
        &[("q", 0.75)],
    );
}

#[test]
fn usage_expands_electrical_ports_once_and_avoids_node_aliases() {
    let dir = common::test_dir("usage_electrical");
    let text = compile_usage(
        &dir,
        r#"module dut(d,d_1,GND,\p-a ,p_a,y);
        inout [1:0] d; electrical [1:0] d;
        inout d_1,GND,\p-a ,p_a,y; electrical d_1,GND,\p-a ,p_a,y;
        analog V(y)<+V(d[1],d[0])+V(d_1,GND)+V(\p-a ,p_a); endmodule"#,
        &[],
    );
    let cards = usage_cards(&text);
    assert_eq!(cards[1], "X1 d_1 d_0 d_1_2 GND_2 p_a p_a_2 y dut");
    run_usage(
        &dir,
        cards,
        "Va d_1 0 1\nVb d_0 0 2\nVc d_1_2 0 3\nVd GND_2 0 4\nVe p_a 0 5\nVf p_a_2 0 6\nRy y 0 1k\n.op",
        &[("y", -3.0)],
    );
}

#[test]
fn usage_selects_an_escaped_module_by_name_and_binds_an_ordinary_alias() {
    let dir = common::test_dir("usage_escaped");
    let text = compile_usage(
        &dir,
        r#"module \device(1) (y); inout y; electrical y;
           parameter real \gain=1 = 4;
           analog V(y)<+\gain=1 ; endmodule"#,
        &[],
    );
    let cards = usage_cards(&text);
    assert!(cards[0].ends_with(r#" va_device module="device(1)""#));
    assert_eq!(cards[1], "X1 y va_device");
    assert!(!text.contains("Optional override"));
    run_usage(&dir, cards, "Ry y 0 1k\n.op", &[("y", 4.0)]);
}

#[test]
fn usage_preserves_param_given_unless_the_printed_override_is_chosen() {
    let dir = common::test_dir("usage_override");
    let text = compile_usage(
        &dir,
        "module given(y); inout y; electrical y; parameter real gain=1;
         analog V(y)<+($param_given(gain)?gain:7); endmodule",
        &[],
    );
    let [source, bare] = usage_cards(&text);
    assert_eq!(bare, "X1 y given");
    assert!(text.contains("Optional override"));
    let explicit = text
        .lines()
        .find_map(|line| {
            line.strip_prefix("  * ")
                .filter(|card| card.starts_with("X1 "))
        })
        .unwrap();
    assert_eq!(explicit, "X1 y given gain=1");
    run_usage(&dir, [source, bare], "Ry y 0 1k\n.op", &[("y", 7.0)]);
    run_usage(&dir, [source, explicit], "Ry y 0 1k\n.op", &[("y", 1.0)]);
}

#[test]
fn usage_keeps_a_portless_module_portless() {
    let dir = common::test_dir("usage_no_ports");
    let text = compile_usage(&dir, "module dut; reg a; initial a=1; endmodule", &[]);
    let cards = usage_cards(&text);
    assert_eq!(cards[1], "X1 dut");
    run_usage(
        &dir,
        cards,
        "V1 n 0 1\nR1 n 0 1k\n.tran 0.1n 1n",
        &[("n", 1.0)],
    );
}

#[test]
fn preprocessing_diagnostics_name_the_authored_include_and_line() {
    let dir = common::test_dir("preprocessor_location");
    let root = dir.join("model.va");
    let header = dir.join("bad.vams");
    std::fs::write(&root, format!("`include \"bad.vams\"\n{SOURCE}")).unwrap();
    std::fs::write(&header, "// invalid conditional\n`else\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "compile-va"])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "veriloga_error");
    assert_eq!(error["error"]["line"], 2, "{error}");
    assert_eq!(
        std::path::Path::new(error["error"]["path"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        header.canonicalize().unwrap()
    );
}

#[test]
fn unsupported_analog_expressions_suggest_valid_alternatives() {
    let dir = common::test_dir("analog_expression_diagnostics");
    let path = dir.join("expr.va");
    for (constant, executable, hints) in [
        ("round(2.8)", "round(V(p))", ["round()", "integer", "$rtoi"]),
        ("1.0 === 2.0", "V(p) === 2.0", ["===", "== or !=", "real"]),
        ("1.0 !== 2.0", "V(p) !== 2.0", ["!==", "== or !=", "real"]),
    ] {
        for body in [
            format!("parameter real q=({constant}); analog I(p)<+q;"),
            format!("analog I(p)<+({executable});"),
        ] {
            let source = format!("module expr(p); inout p; electrical p;\n{body}\nendmodule\n");
            std::fs::write(&path, source).unwrap();
            let output = common::quiet_json_errors(&["compile-va", path.to_str().unwrap()]);
            assert_eq!(output.status.code(), Some(1), "{body}: {output:?}");
            let report = common::stderr_document(&output);
            let diagnostic = &report["error"]["diagnostics"][0];
            assert_eq!(diagnostic["phase"], "Semantic", "{report}");
            assert_eq!(diagnostic["line"], 2, "{report}");
            let message = diagnostic["message"].as_str().unwrap();
            for hint in hints {
                assert!(
                    message.contains(hint),
                    "{body}: missing {hint:?} in {message}"
                );
            }
        }
    }
}

#[test]
fn compiler_diagnostics_identify_original_include_and_macro_locations() {
    let dir = common::test_dir("compiler_locations");
    let root = dir.join("root.va");
    let child = dir.join("child.va");
    let output_path = dir.join("interface.json");
    std::fs::write(
        &root,
        "`include \"disciplines.vams\"\n`include \"child.va\"\n",
    )
    .unwrap();
    for (body, phase, expected_line, token) in [
        ("analog I(p,n) <+ @;", "Parser", 4, "@"),
        ("analog I(p,n) <+ \u{a3};", "Lexer", 4, "\u{a3}"),
        (
            "parameter real R=1;\nparameter real R=2;",
            "Semantic",
            5,
            "R",
        ),
        ("`define BAD @\nanalog I(p,n) <+ `BAD;", "Parser", 5, "`BAD"),
    ] {
        let source = format!(
            "// original child\nmodule selected(p,n);\ninout p,n; electrical p,n;\n{body}\nendmodule\n"
        );
        std::fs::write(&child, &source).unwrap();
        std::fs::write(&output_path, "previous interface").unwrap();
        for format in ["text", "json"] {
            let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
                .args(["--quiet", "--error-format", format, "compile-va"])
                .arg(&root)
                .arg("-o")
                .arg(&output_path)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            let stderr = String::from_utf8(output.stderr).unwrap();
            if format == "text" {
                assert!(!stderr.contains("at offset"), "{stderr}");
                assert!(
                    stderr.contains(&format!("child.va:{expected_line}:")),
                    "{stderr}"
                );
            } else {
                let error: serde_json::Value = serde_json::from_str(&stderr).unwrap();
                assert_eq!(error["error"]["line"], expected_line, "{error}");
                assert!(
                    !error["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("at offset"),
                    "{error}"
                );
                let diagnostics = error["error"]["diagnostics"].as_array().unwrap();
                assert_eq!(diagnostics.len(), 1, "{error}");
                let diagnostic = &diagnostics[0];
                assert_eq!(diagnostic["phase"], phase, "{error}");
                assert_eq!(diagnostic["line"], expected_line, "{error}");
                assert_eq!(
                    std::path::Path::new(diagnostic["path"].as_str().unwrap())
                        .canonicalize()
                        .unwrap(),
                    child.canonicalize().unwrap()
                );
                let start = diagnostic["byte_start"].as_u64().unwrap() as usize;
                let end = diagnostic["byte_end"].as_u64().unwrap() as usize;
                assert!(source[start..end].contains(token), "{error}");
                if token == "`BAD" {
                    // The invocation's column, not the start of its line.
                    assert_eq!(diagnostic["column"], 18, "{error}");
                }
                assert!(diagnostic["code"].as_str().unwrap().starts_with("VA-"));
                assert!(diagnostic.get("source").is_none(), "{error}");
            }
            assert_eq!(
                std::fs::read_to_string(&output_path).unwrap(),
                "previous interface"
            );
        }
    }
}

#[test]
fn successful_compilation_reports_warnings_and_retains_them_when_quiet() {
    let dir = common::test_dir("compiler_warnings");
    let root = dir.join("root.va");
    let child = dir.join("child.va");
    let summary = dir.join("interface.json");
    std::fs::write(&root, "`include \"child.va\"\n").unwrap();
    std::fs::write(
        &child,
        "module chatty(p,n);\ninout p,n; electrical p,n; real g, h;\nanalog begin\n I(p,n) <+ g * V(p,n);\n I(p,n) <+ h * V(p,n);\nend\nendmodule\n",
    )
    .unwrap();
    for quiet in [false, true] {
        for format in ["text", "json"] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
            if quiet {
                command.arg("--quiet");
            }
            let output = command
                .args(["--error-format", format, "compile-va"])
                .arg(&root)
                .arg("-o")
                .arg(&summary)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let interface = common::read_json(&summary);
            let warnings = interface["diagnostics"]
                .as_array()
                .expect("compiler warnings retained in interface");
            assert_eq!(warnings.len(), 2, "{interface}");
            for (warning, line) in warnings.iter().zip([4, 5]) {
                assert_eq!(warning["severity"], "Warning");
                assert_eq!(warning["code"], "VA-SEM-NEVER-ASSIGNED");
                assert_eq!(warning["line"], line);
                assert_eq!(warning["column"], 12);
                assert_eq!(
                    std::path::Path::new(warning["path"].as_str().unwrap())
                        .canonicalize()
                        .unwrap(),
                    child.canonicalize().unwrap()
                );
            }
            if quiet {
                assert!(output.stdout.is_empty(), "{output:?}");
                assert!(output.stderr.is_empty(), "{output:?}");
            } else if format == "json" {
                let records: Vec<serde_json::Value> = String::from_utf8(output.stderr)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert_eq!(records.len(), 2, "{records:?}");
                for (record, warning) in records.iter().zip(warnings) {
                    assert_eq!(record["schema"], "rspice.diagnostic");
                    assert_eq!(&record["diagnostic"], warning);
                    assert_eq!(record["run_id"], interface["run_id"]);
                }
            } else {
                let text = String::from_utf8(output.stderr).unwrap();
                assert!(text.contains("Warning: "), "{text}");
                assert!(text.contains("child.va:4:12:"), "{text}");
                assert!(text.contains("child.va:5:12:"), "{text}");
                assert!(text.contains("'g'"), "{text}");
                assert!(text.contains("'h'"), "{text}");
            }
        }
    }
}

#[test]
fn the_interface_states_parameters_as_declared() {
    let dir = common::test_dir("declared_parameters");
    let input = dir.join("prm.va");
    let summary = dir.join("prm.json");
    std::fs::write(
        &input,
        "`include \"disciplines.vams\"\n\
         module leaf(p,n);\ninout p,n; electrical p,n;\nparameter real r = 1;\n\
         analog I(p,n) <+ V(p,n)/r;\nendmodule\n\
         module prm(a,b);\ninout a,b; electrical a,b;\n\
         parameter real r = 1k from (0:inf);\n\
         parameter real g = 2 from [0:10] exclude 5;\n\
         parameter integer m = 3 from [1:8];\n\
         parameter real dep = 2 * r;\n\
         parameter real lim = 1 from [0:r);\n\
         parameter string mode = \"fast\";\n\
         leaf #(.r(r)) child (a, b);\n\
         analog I(a,b) <+ (dep + g + m + lim + ((mode == \"slow\") ? 2 : 1)) * 1e-3 * V(a,b);\n\
         endmodule\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("compile-va")
        .arg(&input)
        .args(["--module", "prm", "-o"])
        .arg(&summary)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    // The public parameters only: the child's hidden slot is not one, and
    // printed as `__rspice_h0_r` with default 0 it named neither.
    let interface = common::read_json(&summary);
    let parameters = interface["parameters"].as_array().unwrap();
    let names: Vec<_> = parameters
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["r", "g", "m", "dep", "lim", "mode"], "{interface}");
    let parameter = |name: &str| parameters.iter().find(|p| p["name"] == name).unwrap();
    // A default computed from another parameter was reported as 0.
    assert_eq!(parameter("dep")["default"], serde_json::Value::Null);
    assert_eq!(parameter("dep")["default_expression"], "2 * r");
    // A string default was reported as 0.
    assert_eq!(parameter("mode")["type"], "string");
    assert_eq!(parameter("mode")["default"], "fast");
    assert_eq!(parameter("m")["type"], "integer");
    assert_eq!(parameter("m")["default"], 3);
    assert_eq!(parameter("r")["default"], 1000.0);
    assert_eq!(
        parameter("r")["default_expression"],
        serde_json::Value::Null
    );
    // `(0:inf)` read as `[0:inf)`: the open end was lost.
    assert_eq!(parameter("r")["min"], 0.0);
    assert_eq!(parameter("r")["min_exclusive"], true);
    assert_eq!(parameter("r")["max"], serde_json::Value::Null);
    assert_eq!(parameter("g")["min_exclusive"], false);
    assert_eq!(parameter("g")["max"], 10.0);
    assert_eq!(parameter("g")["max_exclusive"], false);
    assert_eq!(parameter("g")["exclude"], serde_json::json!([5.0]));
    assert_eq!(parameter("lim")["max"], serde_json::Value::Null);
    assert_eq!(parameter("lim")["max_expression"], "r");
    assert_eq!(parameter("lim")["max_exclusive"], true);

    let table = String::from_utf8(output.stdout).unwrap();
    assert!(!table.contains("__rspice"), "{table}");
    for row in [
        ["dep ", "real", "2 * r", "-"],
        ["mode ", "string", "\"fast\"", "-"],
        ["m ", "integer", "3", "[1:8]"],
        ["r ", "real", "1e3", "(0:inf)"],
        ["g ", "real", "2", "[0:10] exclude 5"],
        ["lim ", "real", "1", "[0:r)"],
    ] {
        let line = table
            .lines()
            .find(|line| line.trim_start().starts_with(row[0]))
            .unwrap_or_else(|| panic!("no row for {}: {table}", row[0]));
        let cells: Vec<_> = line.split_whitespace().collect();
        assert_eq!(cells[1], row[1], "{line}");
        assert!(
            line.contains(row[2]) && line.trim_end().ends_with(row[3]),
            "{line}"
        );
    }
}

/// A module with digital declarations compiles as it does in a project: the
/// compiler runs with AMS enabled, and the digital half is the mixed host's.
#[test]
fn a_module_with_digital_declarations_compiles_as_in_a_project() {
    let dir = common::test_dir("ams_digital_declarations");
    let input = dir.join("ams_cmp.vams");
    let summary = dir.join("ams_cmp.json");
    std::fs::write(
        &input,
        "`include \"disciplines.vams\"\n\
         module cmp(inp, inn, q, clk);\n\
         input inp, inn, clk;\n\
         output q;\n\
         electrical inp, inn;\n\
         logic clk;\n\
         reg q;\n\
         always @(posedge clk) q <= (V(inp) > V(inn));\n\
         endmodule\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("compile-va")
        .arg(&input)
        .arg("-o")
        .arg(&summary)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let interface = common::read_json(&summary);
    assert_eq!(interface["model"], "cmp", "{interface}");
    assert_eq!(
        interface["terminals"],
        serde_json::json!(["inp", "inn", "q", "clk"]),
        "{interface}"
    );
}

#[test]
fn a_module_built_from_spice_primitives_compiles_as_a_run_reads_it() {
    let dir = common::test_dir("spice_primitives");
    let input = dir.join("divider.va");
    std::fs::write(
        &input,
        "`include \"disciplines.vams\"\nmodule divider(a, o);\n  inout a, o; electrical a, o;\n  electrical gnd; ground gnd;\n  resistor #(.r(2k)) r1 (a, o);\n  resistor #(.r(1k)) r2 (o, gnd);\nendmodule\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "compile-va"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn compile_help_distinguishes_source_checks_native_qualification_and_deck_execution() {
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["compile-va", "--help"])
        .output()
        .unwrap();
    common::passed(&output);
    let help = String::from_utf8(output.stdout).unwrap();
    let normalized = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for term in [
        "module interface",
        "--backend native",
        "rspice run",
        "offline Rust",
        "supported in subsets",
    ] {
        assert!(normalized.contains(term), "{normalized}");
    }
}

#[test]
fn runtime_only_event_validation_reports_the_source_and_a_working_replacement() {
    let root = common::test_dir("clock_subscription");
    let module = root.join("sample.vams");
    let deck = root.join("sample.cir");
    let source = "module top(p); inout p; electrical p; reg data; real count;\ninitial data=0;\nanalog begin\n @($time ^ data) count=count+1;\n V(p)<+count;\nend\nendmodule\n";
    std::fs::write(&module, source).unwrap();
    std::fs::write(
        &deck,
        "Signal subscription\n.va \"sample.vams\"\nR1 x 0 1k\nX1 x top\n.tran 1p 5p\n.end\n",
    )
    .unwrap();
    common::passed(&common::quiet_json_errors(&[
        "compile-va",
        module.to_str().unwrap(),
    ]));
    let run = || common::quiet_json_errors(&["run", deck.to_str().unwrap(), "--no-store"]);
    let refused = run();
    assert!(!refused.status.success());
    let report = common::stderr_document(&refused);
    let diagnostic = &report["error"]["diagnostics"][0];
    assert!(
        diagnostic["path"]
            .as_str()
            .unwrap()
            .ends_with("sample.vams"),
        "{report}"
    );
    assert_eq!(diagnostic["line"], 4, "{report}");
    assert_eq!(diagnostic["column"], 4, "{report}");
    let message = diagnostic["message"].as_str().unwrap();
    assert!(
        message.contains("host state")
            && message.contains("signal change")
            && message.contains("timer"),
        "{message}"
    );
    for replacement in ["data", "timer(1p, 1p)"] {
        std::fs::write(&module, source.replace("$time ^ data", replacement)).unwrap();
        common::passed(&run());
    }
}
