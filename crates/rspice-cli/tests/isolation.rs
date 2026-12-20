//! Isolation must reach both the configuration and engine input paths.
mod common;
use serde_json::Value;
use std::process::Command;

#[test]
fn isolation_keeps_declared_layers_and_ignores_ambient_overrides() {
    let dir = common::test_dir("isolate");
    let home = dir.join("user");
    let include = dir.join("ambient");
    std::fs::create_dir_all(home.join("rspice")).unwrap();
    std::fs::create_dir(&include).unwrap();
    std::fs::write(home.join("rspice/config.toml"), "broken = [").unwrap();
    std::fs::write(dir.join(".rspicerc"), "invalid = [").unwrap();
    let explicit = "[simulation]\ntemperature=43.0\n";
    std::fs::write(dir.join("explicit.toml"), explicit).unwrap();
    let deck = "isolated\nV1 out 0 1\nR1 out 0 1k\n.op\n.meas op t param='TEMP'\n.end\n";
    std::fs::write(dir.join("deck.cir"), deck).unwrap();
    let run = |hostile: bool, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
        command
            .current_dir(&dir)
            .args(["--quiet", "--error-format", "json"])
            .args(args);
        for key in ["HOME", "APPDATA", "XDG_CONFIG_HOME", "USERPROFILE"] {
            command.env(key, &home);
        }
        if hostile {
            command
                .env("RSPICE_MAX_BATCH_RUNS", "bogus")
                .env("RSPICE_SOLVER", "bad-secret")
                .env("RSPICE_TEMPERATURE", "95")
                .env(
                    if cfg!(windows) {
                        "RsPiCe_LiBrArY_PaTh"
                    } else {
                        "RSPICE_LIBRARY_PATH"
                    },
                    &include,
                )
                .env("RSPICE_INCLUDE_PATH", &include)
                .env("NGSPICE_INPUT_DIR", &include)
                .env("RSPICE_VERILOGA_CACHE_DIR", dir.join("private-cache"));
        }
        command.output().unwrap()
    };
    let temperature = |args: &[&str], hostile| {
        let result = run(hostile, args);
        assert!(result.status.success(), "{result:?}");
        let summary: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert!(result.stderr.is_empty(), "{result:?}");
        assert!(!summary.to_string().contains("bad-secret"));
        summary["runs"][0]["measurements"][0]["value"]
            .as_f64()
            .unwrap()
    };
    let isolated = ["--isolated", "run", "deck.cir", "--summary", "-"];
    assert_eq!(temperature(&isolated, true), temperature(&isolated, false));
    assert_eq!(
        temperature(
            &[
                "--config",
                "explicit.toml",
                "run",
                "deck.cir",
                "--isolated",
                "--summary",
                "-"
            ],
            true
        ),
        43.
    );
    assert!(!run(true, &["run", "deck.cir"]).status.success());
    let replace = run(
        true,
        &[
            "--isolated",
            "--config",
            "explicit.toml",
            "run",
            "deck.cir",
            "--summary",
            "explicit.toml",
        ],
    );
    assert_eq!(replace.status.code(), Some(2), "{replace:?}");
    assert_eq!(
        std::fs::read_to_string(dir.join("explicit.toml")).unwrap(),
        explicit
    );
    std::fs::write(include.join("local.inc"), "V1 out 0 1\n").unwrap();
    std::fs::write(
        dir.join("deck.cir"),
        deck.replace("V1 out 0 1", ".include local.inc"),
    )
    .unwrap();
    assert!(!run(true, &isolated).status.success());
    assert_eq!(
        temperature(
            &[
                "--isolated",
                "--config",
                "explicit.toml",
                "run",
                "deck.cir",
                "-I",
                "ambient",
                "--summary",
                "-"
            ],
            true
        ),
        43.
    );
    assert!(!dir.join("private-cache").exists());
}

#[test]
fn isolated_includes_use_the_declaring_directory_and_declared_roots_on_every_replay() {
    use std::io::Write as _;
    use std::process::Stdio;
    let dir = common::test_dir("explicit-search");
    std::fs::create_dir_all(dir.join("board/sub/lib")).unwrap();
    std::fs::create_dir_all(dir.join("approved")).unwrap();
    std::fs::write(dir.join("ci.toml"), "[simulation]\ntemperature=41.0\n").unwrap();
    std::fs::write(dir.join("board/amp.cir"),"amp\n.include sub/wrapper.inc\n.param p=1\n.step param p list 1 2\n.op\n.meas op v max V(out)\n.end\n").unwrap();
    std::fs::write(
        dir.join("board/sub/wrapper.inc"),
        ".include parts.inc\nV1 out 0 {p*gain}\nR1 out 0 1k\n",
    )
    .unwrap();
    for (name, gain) in [
        ("board/parts.inc", 4),
        ("parts.inc", 5),
        ("board/sub/lib/parts.inc", 6),
        ("approved/parts.inc", 2),
    ] {
        std::fs::write(dir.join(name), format!(".param gain={gain}\n")).unwrap();
    }
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rspice"));
        cmd.current_dir(&dir)
            .args(["--config", "ci.toml", "--quiet"]);
        cmd
    };
    let root = |flags: &[&str]| {
        command()
            .args(["run", "board/amp.cir", "--summary", "-"])
            .args(flags)
            .output()
            .unwrap()
    };
    let voltages = |output: std::process::Output| {
        assert!(output.status.success(), "{output:?}");
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        summary["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["measurements"][0]["value"].as_f64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(voltages(root(&["-I", "approved"])), [4., 8.]);
    for (fallback, gain) in [
        ("board/parts.inc", 4.),
        ("parts.inc", 5.),
        ("board/sub/lib/parts.inc", 6.),
    ] {
        assert_eq!(voltages(root(&[])), [gain, 2. * gain]);
        assert_eq!(root(&["--isolated"]).status.code(), Some(65));
        assert_eq!(voltages(root(&["--isolated", "-I", "approved"])), [2., 4.]);
        std::fs::remove_file(dir.join(fallback)).unwrap();
    }
    let output = root(&["--isolated", "-I", "approved", "--dry-run"]);
    let plan: Value = serde_json::from_slice(&output.stdout).unwrap();
    let key = plan["runs"][0]["settings_id"].as_str().unwrap();
    assert_eq!(
        plan["reproducibility"]["settings"][key]["temperature_source"],
        "configuration"
    );
    std::fs::write(dir.join("board/sub/parts.inc"), ".param gain=3\n").unwrap();
    assert_eq!(voltages(root(&["--isolated", "-I", "approved"])), [3., 6.]);
    std::fs::write(dir.join("parts.inc"), "V1 out 0 7\nR1 out 0 1k\n").unwrap();
    let mut child = command()
        .args(["--isolated", "run", "-", "--summary", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"stdin\n.include parts.inc\n.op\n.meas op v max V(out)\n.end\n")
        .unwrap();
    assert_eq!(voltages(child.wait_with_output().unwrap()), [7.]);
}

#[test]
fn isolated_hdl_cannot_resolve_a_shadow_model_in_the_working_directory() {
    let dir = common::test_dir("hdl-explicit-search");
    std::fs::create_dir(dir.join("deck")).unwrap();
    std::fs::write(
        dir.join("talker.va"),
        include_str!("fixtures/cli_release/talker.va"),
    )
    .unwrap();
    std::fs::write(
        dir.join("deck/mixed.cir"),
        include_str!("fixtures/cli_release/mixed.cir"),
    )
    .unwrap();
    let prepare = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args(["--isolated", "run", "deck/mixed.cir", "--dry-run"])
            .args(flags)
            .output()
            .unwrap()
    };
    let missing = prepare(&[]);
    assert_eq!(missing.status.code(), Some(65), "{missing:?}");
    let declared = prepare(&["-I", "."]);
    assert!(declared.status.success(), "{declared:?}");
    let plan: Value = serde_json::from_slice(&declared.stdout).unwrap();
    assert!(
        plan["reproducibility"]["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["path"].as_str().unwrap().ends_with("talker.va"))
    );
}

#[test]
fn isolated_study_uses_only_declared_model_paths() {
    let dir = common::test_dir("isolated-study");
    std::fs::create_dir(dir.join("models")).unwrap();
    std::fs::write(dir.join("ci.toml"), "").unwrap();
    std::fs::write(
        dir.join("study.cir"),
        "bias\n.lib devices.lib tt\nV1 out 0 {k}\nR1 out 0 1k\n.end\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("models/devices.lib"),
        "* models\n.lib tt\n.param k=1\n.endl tt\n",
    )
    .unwrap();
    let mut input: Value =
        serde_json::from_str(include_str!("fixtures/cli_release/study.json")).unwrap();
    std::fs::write(dir.join("study.json"), input.to_string()).unwrap();
    let plan = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&dir)
            .args([
                "--config",
                "ci.toml",
                "study",
                "plan",
                "study.json",
                "--json",
            ])
            .args(flags)
            .output()
            .unwrap()
    };
    let normal = plan(&[]);
    assert!(normal.status.success(), "{normal:?}");
    let missing = plan(&["--isolated"]);
    assert!(!missing.status.success(), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stdout).contains("devices.lib")
            || String::from_utf8_lossy(&missing.stderr).contains("devices.lib")
    );
    input["circuit"]["include_search_paths"] = serde_json::json!(["models"]);
    std::fs::write(dir.join("study.json"), input.to_string()).unwrap();
    let declared = plan(&["--isolated"]);
    assert!(declared.status.success(), "{declared:?}");
}
