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
