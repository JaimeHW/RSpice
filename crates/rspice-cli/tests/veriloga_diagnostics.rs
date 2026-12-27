mod common;

use std::process::Command;

fn switched_deck(root: &std::path::Path, folder: &str, display_file: bool) -> std::path::PathBuf {
    let deck = root.join(folder);
    std::fs::create_dir(&deck).unwrap();
    let display = if display_file {
        "initial $display(\"%s\", `__FILE__);"
    } else {
        ""
    };
    std::fs::write(deck.join("flip.sv"), format!(
        "`timescale 1ns/1ps\nmodule flip(output logic q=1'b0);\n always #1 q = ~q;\n{display}\nendmodule\n"
    )).unwrap();
    std::fs::write(deck.join("load.va"),
        "`include \"disciplines.vams\"\nmodule load(p,n);\ninout p,n; electrical p,n;\nanalog I(p,n) <+ V(p,n)/1000;\nendmodule\n"
    ).unwrap();
    std::fs::write(deck.join("deck.cir"),
        "test\n.hdl \"flip.sv\"\n.hdl \"load.va\"\nxlogic q flip\nxload n 0 load\nvdd n 0 1\n.tran 100p 6.5n\n.end\n"
    ).unwrap();
    deck
}

fn run_switched_deck(
    deck: &std::path::Path,
    cache: &std::path::Path,
    args: &[&str],
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(deck)
        .args([
            "--log-level",
            "debug",
            "run",
            "deck.cir",
            "--no-store",
            "-f",
            "json",
            "-o",
            "out.json",
        ])
        .args(args)
        .env("RSPICE_VERILOGA_CACHE_DIR", cache)
        .output()
        .unwrap()
}

#[test]
fn cache_relocation_keeps_the_current_origins_and_the_checkpoint_identity() {
    let root = common::test_dir("sv_moved");
    let a = switched_deck(&root, "first", false);
    let b = switched_deck(&root, "second-tree", false);
    let shared = root.join("shared");
    let fresh = root.join("fresh");
    let checkpoint = ["--checkpoint", "mid.chk", "--tran-stop", "2.3n"];
    common::passed(&run_switched_deck(&a, &shared, &checkpoint));
    common::passed(&run_switched_deck(&b, &fresh, &checkpoint));
    // A moved tree must hit the same modules without retaining the previous
    // declaration or process path. Then resume A against the cache B produced.
    for (deck, cache, args) in [
        (&b, &shared, &[][..]),
        (&a, &shared, &[][..]),
        (&a, &fresh, &["--resume", "mid.chk"][..]),
    ] {
        let output = run_switched_deck(deck, cache, args);
        common::passed(&output);
        let logs = String::from_utf8_lossy(&output.stderr);
        assert!(
            logs.matches("Verilog-A cache hit (disk)").count() >= 2,
            "{logs}"
        );
        let doc = common::read_json(&deck.join("out.json"));
        let q = &doc["payload"]["hdlSources"][0];
        assert_eq!(q["identifier"], "q");
        for site in [&q["declaration"], &q["drivers"][0]["source"]] {
            let path = site["file"].as_str().unwrap();
            assert_eq!(
                std::fs::canonicalize(path).unwrap(),
                deck.join("flip.sv").canonicalize().unwrap()
            );
        }
    }
    let source = a.join("flip.sv");
    let edit = std::fs::read_to_string(&source)
        .unwrap()
        .replace("#1", "#2");
    std::fs::write(source, edit).unwrap();
    let rejected = run_switched_deck(&a, &shared, &["--resume", "mid.chk"]);
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("different netlist"),
        "{rejected:?}"
    );
}

#[test]
fn ordered_roots_and_live_headers_key_disk_cache_and_checkpoint_replay() {
    use std::fs::write;
    let root = common::test_dir("sv_root_cache");
    let cache = root.join("cache");
    write(
        root.join("defs.sv"),
        "`timescale 1ns/1ps\n`include \"flags.sv\"\n`include \"empty.sv\"\n\
        `include \"active.svh\"\n`ifdef OMIT\n`include \"unused.svh\"\n`endif\n",
    )
    .unwrap();
    write(
        root.join("flags.sv"),
        "`ifdef SEEN\n`define TWICE\n`endif\n`define SEEN\n",
    )
    .unwrap();
    write(root.join("empty.sv"), "// no definitions\n").unwrap();
    write(
        root.join("top.sv"),
        "module top(output logic q);\n`ifdef TWICE\ninitial q=1;\n\
        `else\ninitial q=0;\n`endif\nendmodule\n",
    )
    .unwrap();
    write(root.join("active.svh"), "// clear\n").unwrap();
    write(root.join("unused.svh"), "excluded\n").unwrap();

    let run = |second: &str, args: &[&str], warm: bool| {
        write(
            root.join("deck.cir"),
            format!(
                "Ordered sources\n.hdl \"defs.sv\"\n.hdl \"{second}.sv\"\n.hdl \"top.sv\"\n\
             x1 q top\nr1 q 0 1k\n.tran 100p 2n\n.end\n"
            ),
        )
        .unwrap();
        let output = run_switched_deck(&root, &cache, args);
        common::passed(&output);
        let log = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            log.matches("Verilog-A cache hit (disk)").count(),
            usize::from(warm),
            "{log}"
        );
        assert_eq!(
            log.matches("Verilog-A cache miss, compiling").count(),
            usize::from(!warm),
            "{log}"
        );
        let doc = common::read_json(&root.join("out.json"));
        let q = &doc["payload"]["digitalTraces"][0];
        assert_eq!(q["nodeName"], "Q");
        let points = q["points"].as_array().unwrap();
        assert_eq!(points.len(), 1);
        points[0]["state"].as_str().unwrap().to_owned()
    };

    // Both extra roots were already included. Only the second use of flags
    // defines TWICE. Each invocation starts a fresh process sharing one cache.
    assert_eq!(run("empty", &[], false), "zero");
    assert_eq!(run("flags", &[], false), "one");
    let save = ["--checkpoint", "a.chk", "--tran-stop", "0.8n"];
    assert_eq!(run("empty", &save, true), "zero");
    write(root.join("unused.svh"), "still excluded\n").unwrap();
    let resume = ["--resume", "a.chk"];
    assert_eq!(run("empty", &resume, true), "zero");

    write(root.join("active.svh"), "`define TWICE\n").unwrap();
    assert_eq!(run("empty", &[], false), "one");
    let stale = run_switched_deck(&root, &cache, &resume);
    assert!(!stale.status.success());
    let error = String::from_utf8_lossy(&stale.stderr);
    assert!(
        error.contains("checkpoint") && error.contains("differ"),
        "{error}"
    );
}

#[test]
fn cached_line_directives_keep_presumed_sites_separate_from_real_header_paths() {
    let root = common::test_dir("sv_line_cache");
    let a = switched_deck(&root, "first", false);
    let b = switched_deck(&root, "second", false);
    for (deck, line) in [(&a, 40), (&b, 70)] {
        std::fs::create_dir(deck.join("rtl")).unwrap();
        std::fs::write(
            deck.join("flip.sv"),
            "`timescale 1ns/1ps\n`include \"rtl/core.svh\"\n",
        )
        .unwrap();
        std::fs::write(deck.join("rtl/core.svh"), format!(
            "`line {line} \"generated/flip.sv\" 1\nmodule flip(output logic q=1'b0);\n always #1 q=~q;\n initial $warning(\"mapped\");\nendmodule\n"
        )).unwrap();
    }
    for (deck, line, warm) in [
        (&a, 40, false),
        (&b, 70, false),
        (&a, 40, true),
        (&b, 70, true),
        (&a, 40, true),
    ] {
        let output = run_switched_deck(deck, &root.join("shared"), &[]);
        common::passed(&output);
        let logs = String::from_utf8_lossy(&output.stderr);
        if warm {
            assert!(
                logs.matches("Verilog-A cache hit (disk)").count() >= 2,
                "{logs}"
            );
        }
        assert!(logs.contains(&format!("flip.sv:{}", line + 2)), "{logs}");
        let doc = common::read_json(&deck.join("out.json"));
        let q = &doc["payload"]["hdlSources"][0];
        for (site, expected) in [
            (&q["declaration"], line),
            (&q["drivers"][0]["source"], line + 1),
        ] {
            assert_eq!(site["file"], "generated/flip.sv", "{q}");
            assert_eq!(site["line"], expected, "{q}");
        }
    }
}

#[test]
fn file_macro_in_a_child_keys_the_cached_parent_as_well() {
    let root = common::test_dir("sv_child_file");
    let a = switched_deck(&root, "first", true);
    let b = switched_deck(&root, "second", true);
    for deck in [&a, &b] {
        std::fs::write(
            deck.join("top.sv"),
            "module top(output wire q); flip u(q); endmodule\n",
        )
        .unwrap();
        std::fs::write(
            deck.join("deck.cir"),
            "test\n.hdl \"flip.sv\"\n.hdl \"top.sv\"\nxlogic q top\n.tran 100p 6.5n\n.end\n",
        )
        .unwrap();
    }
    for (deck, name, warm) in [
        (&a, "first", false),
        (&b, "second", false),
        (&a, "first", true),
        (&b, "second", true),
    ] {
        let output = run_switched_deck(deck, &root.join("shared"), &[]);
        common::passed(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout
                .lines()
                .any(|line| std::path::Path::new(line).ends_with(format!("{name}/flip.sv"))),
            "{stdout}"
        );
        let logs = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            logs.matches("Verilog-A cache hit (disk)").count(),
            if warm { 2 } else { 0 },
            "{logs}"
        );
    }
}

#[test]
fn cache_treats_file_expansions_as_real_values() {
    let root = common::test_dir("sv_file");
    let a = switched_deck(&root, "first", true);
    let b = switched_deck(&root, "second-tree", true);
    for (deck, label, warm) in [
        (&a, "first", false),
        (&b, "second-tree", false),
        (&a, "first", true),
    ] {
        let output = run_switched_deck(deck, &root.join("cache"), &[]);
        common::passed(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout
                .lines()
                .any(|line| std::path::Path::new(line).ends_with(format!("{label}/flip.sv"))),
            "{stdout}"
        );
        if warm {
            let logs = String::from_utf8_lossy(&output.stderr);
            assert!(
                logs.matches("Verilog-A cache hit (disk)").count() >= 2,
                "{logs}"
            );
        }
    }
}

fn fixture(name: &str) -> (common::TestDirectory, std::path::PathBuf) {
    let root = common::test_dir(name);
    std::fs::write(root.join("model.va"), "`include \"child.va\"\n").unwrap();
    std::fs::write(root.join("child.va"), "module chatty(p,n);\ninout p,n; electrical p,n; real unset;\nanalog begin\n I(p,n) <+ unset;\n I(p,n) <+ V(p,n);\nend\nendmodule\n").unwrap();
    let deck = root.join("op.cir");
    std::fs::write(
        &deck,
        "Compiler warnings\n.va \"model.va\"\nV1 p 0 1\nX1 p 0 chatty\n.op\n.op\n.end\n",
    )
    .unwrap();
    (root, deck)
}

#[test]
fn cached_timescale_warnings_belong_to_the_directory_being_checked() {
    let root = common::test_dir("timescale_cache");
    for folder in ["original-checkout", "moved-checkout"] {
        let project = root.join(folder);
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("unit.v"), "`timescale 10ns/1ns\n").unwrap();
        std::fs::write(
            project.join("edge.v"),
            "module edge_test(output reg clk); initial begin clk=0; #1 clk=1; end endmodule\n",
        )
        .unwrap();
        let deck = project.join("wrapper.cir");
        std::fs::write(
            &deck,
            "test\n.hdl \"unit.v\"\n.hdl \"edge.v\"\nX1 clk edge_test\n.tran 1n 2n\n.end\n",
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--error-format", "json", "--log-level", "debug", "check"])
            .arg(&deck)
            .arg("--json")
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let checked: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let warning = checked["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["code"] == "VA-UNIT-TIMESCALE-INHERITED")
            .unwrap();
        let message = warning["message"].as_str().unwrap();
        assert!(
            message.contains("unit.v")
                && message.contains("edge.v")
                && message.contains("10ns/1ns"),
            "{message}"
        );
        assert!(!message.contains("original-checkout"), "{message}");
        assert!(
            warning["diagnostic"]["path"]
                .as_str()
                .unwrap()
                .contains(folder),
            "{warning}"
        );
        if folder == "moved-checkout" {
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(stderr.contains("Verilog-A cache hit (disk)"), "{stderr}");
        }
    }
}

#[test]
fn runtime_warnings_survive_disk_cache_hits_and_are_not_repeated_per_analysis() {
    let (root, deck) = fixture("runtime_compiler_warnings");
    for cache_hit in [false, true] {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args([
                "--error-format",
                "json",
                "--log-level",
                if cache_hit { "debug" } else { "off" },
                "run",
            ])
            .arg(&deck)
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stderr).unwrap();
        let records: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        if cache_hit {
            assert!(
                records.iter().any(|record| record["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("Verilog-A cache hit (disk)"))),
                "{records:?}"
            );
        }
        let warnings: Vec<_> = records
            .iter()
            .filter(|record| record["schema"] == "rspice.diagnostic")
            .collect();
        assert_eq!(warnings.len(), 1, "{text}");
        let warning = &warnings[0]["diagnostic"];
        assert_eq!(warning["code"], "VA-SEM-NEVER-ASSIGNED");
        assert_eq!(warning["line"], 4);
        assert_eq!(warning["column"], 12);
        assert_eq!(
            std::path::Path::new(warning["path"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            root.join("child.va").canonicalize().unwrap()
        );
    }
    assert!(std::fs::read_dir(root.join("cache")).unwrap().any(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|extension| extension == "module")
    }));
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "run"])
        .arg(&deck)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let record: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(record["schema"], "rspice.diagnostic");
    assert_eq!(record["diagnostic"]["code"], "VA-SEM-NEVER-ASSIGNED");
    let plain = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "run"])
        .arg(&deck)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(plain.status.success(), "{plain:?}");
    assert!(
        plain.stdout.is_empty() && plain.stderr.is_empty(),
        "{plain:?}"
    );
}

#[test]
fn check_strict_includes_veriloga_compiler_warnings() {
    let (root, deck) = fixture("check_compiler_warnings");
    for strict in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rspice"));
        command
            .args(["--error-format", "json", "check", "--json"])
            .arg(&deck);
        if strict {
            command.arg("--strict");
        }
        let output = command
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .output()
            .unwrap();
        assert_eq!(output.status.success(), !strict, "{output:?}");
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["valid"], true, "{result}");
        assert_eq!(result["strict_valid"], false, "{result}");
        assert_eq!(result["warnings"].as_array().unwrap().len(), 1, "{result}");
        assert_eq!(result["warnings"][0]["code"], "VA-SEM-NEVER-ASSIGNED");
        let diagnostic = &result["warnings"][0]["diagnostic"];
        if strict {
            let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(
                error["error"]["diagnostics"],
                serde_json::json!([diagnostic])
            );
            assert_eq!(error["error"]["line"], diagnostic["line"]);
            assert_eq!(error["error"]["path"], diagnostic["path"]);
        }
        assert_eq!(diagnostic["line"], 4);
        assert_eq!(diagnostic["column"], 12);
        assert_eq!(
            std::path::Path::new(diagnostic["path"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            root.join("child.va").canonicalize().unwrap()
        );
    }
}

#[test]
fn deck_check_and_run_follow_macros_across_roots_and_protect_selected_headers() {
    use std::fs;
    let root = common::test_dir("sv_unit_includes");
    fs::write(root.join("unit.sv"), "`define ACTIVE\n`define VALUE 1\n").unwrap();
    fs::write(root.join("top.sv"), "`ifdef ACTIVE\n`include \"choice.svh\"\n`else\n\
        `include \"absent.svh\"\n`endif\nmodule top(output logic q);\ninitial q=`VALUE;\nendmodule\n").unwrap();
    let header = "`include \"inner.svh\"\n";
    fs::write(root.join("choice.svh"), header).unwrap();
    fs::write(root.join("inner.svh"), "// active\n").unwrap();
    fs::write(
        root.join("deck.cir"),
        "Shared macros\n.hdl unit.sv\n.hdl top.sv\n\
        x1 q top\nr1 q 0 1k\n.tran 100p 2n\n.end\n",
    )
    .unwrap();
    let command = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(root.path())
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .args(args)
            .output()
            .unwrap()
    };
    let check = command(&["check", "--json", "deck.cir"]);
    common::passed(&check);
    let report: serde_json::Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(report["valid"], true, "{report}");

    let run = |dest: &str| command(&["run", "deck.cir", "--no-store", "-f", "json", "-o", dest]);
    common::passed(&run("out.json"));
    let doc = common::read_json(&root.join("out.json"));
    assert_eq!(
        doc["payload"]["digitalTraces"][0]["points"][0]["state"],
        "one"
    );
    for (dest, original) in [("choice.svh", header), ("inner.svh", "// active\n")] {
        let output = run(dest);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("source"),
            "{output:?}"
        );
        assert_eq!(fs::read_to_string(root.join(dest)).unwrap(), original);
    }
}

#[test]
fn control_runs_retain_compiler_warnings_and_check_refuses_broken_models() {
    let (root, deck) = fixture("control_compiler_warnings");
    let source = std::fs::read_to_string(&deck)
        .unwrap()
        .replace(".op\n.op", ".control\nop\nop\n.endc");
    std::fs::write(&deck, source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--error-format", "json", "run"])
        .arg(&deck)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stderr).unwrap();
    let records: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["diagnostic"]["code"], "VA-SEM-NEVER-ASSIGNED");

    std::fs::write(root.join("child.va"), "module broken(\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--error-format", "json", "check", "--json"])
        .arg(&deck)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["valid"], false, "{result}");
    assert_eq!(
        result["errors"][0]["diagnostic"]["phase"], "Parser",
        "{result}"
    );
    assert_eq!(result["errors"][0]["diagnostic"]["line"], 1, "{result}");
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let diagnostics = result["errors"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|issue| (!issue["diagnostic"].is_null()).then_some(issue["diagnostic"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        error["error"]["diagnostics"],
        serde_json::json!(diagnostics)
    );
}

#[test]
fn check_preserves_source_resource_failures_with_cold_and_warm_caches() {
    for (setting, resource, limit) in [
        ("max_include_depth", "include_depth", 1),
        ("max_expanded_source_bytes", "expanded_source_bytes", 256),
        (
            "max_dependency_source_bytes",
            "dependency_source_bytes",
            256,
        ),
    ] {
        for warm in [false, true] {
            let (root, deck) = fixture(&format!("check_{setting}_{warm}"));
            let child = root.join("child.va");
            let source = std::fs::read_to_string(&child).unwrap();
            let parameters = (0..128)
                .map(|index| format!("parameter real q{index}=1;\n"))
                .collect::<String>();
            std::fs::write(
                &child,
                source.replace(
                    "module chatty(p,n);",
                    &format!("module chatty(p,n);\n{parameters}"),
                ),
            )
            .unwrap();
            let cache = root.join("cache");
            if warm {
                let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
                    .args(["--quiet", "run"])
                    .arg(&deck)
                    .env("RSPICE_VERILOGA_CACHE_DIR", &cache)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                assert!(std::fs::read_dir(&cache).unwrap().any(|entry| {
                    entry
                        .unwrap()
                        .path()
                        .extension()
                        .is_some_and(|extension| extension == "module")
                }));
            }
            let config = root.join("config.toml");
            std::fs::write(&config, format!("[resources]\n{setting}={limit}\n")).unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
                .args(["--quiet", "--error-format", "json", "--config"])
                .arg(&config)
                .args(["check", "--json"])
                .arg(&deck)
                .env("RSPICE_VERILOGA_CACHE_DIR", &cache)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(75),
                "{setting}, warm={warm}: {output:?}"
            );
            let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["error"]["resource"], resource, "{error}");
            assert_eq!(error["error"]["limit"], limit, "{error}");
            assert!(error["error"]["requested"].as_u64().unwrap() > limit);
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["valid"], false, "{report}");
            assert_eq!(
                report["errors"][0]["details"]["resource"], resource,
                "{report}"
            );
        }
    }
}

#[test]
fn fatal_compiler_findings_keep_original_include_locations_in_run_and_check() {
    for (body, phase, line, token) in [
        ("analog I(p,n) <+ @;", "Parser", 4, "@"),
        ("analog I(p,n) <+ \u{a3};", "Lexer", 4, "\u{a3}"),
        (
            "parameter real R=1;\nparameter real R=2;",
            "Semantic",
            5,
            "R",
        ),
        ("`define BAD @\nanalog I(p,n) <+ `BAD;", "Parser", 5, "`BAD"),
        (
            "analog I(p,n) <+ V(p,n) + missing;",
            "Semantic",
            4,
            "missing",
        ),
        (
            "`define BAD missing\nanalog I(p,n) <+ `BAD;",
            "Semantic",
            5,
            "`BAD",
        ),
    ] {
        let (root, deck) = fixture("fatal_compiler_locations");
        let child = root.join("child.va");
        let source = format!(
            "// original child\nmodule chatty(p,n);\ninout p,n; electrical p,n;\n{body}\nendmodule\n"
        );
        std::fs::write(&child, &source).unwrap();
        for command in ["run", "check", "compile-va"] {
            for format in ["text", "json"] {
                let mut process = Command::new(env!("CARGO_BIN_EXE_rspice"));
                process.args([
                    "--quiet",
                    "--log-level",
                    "off",
                    "--error-format",
                    format,
                    command,
                ]);
                if command == "check" && format == "json" {
                    process.arg("--json");
                }
                let summary = root.join("summary.json");
                if command == "run" {
                    process.arg("--summary").arg(&summary);
                }
                let output = process
                    .arg(if command == "compile-va" {
                        root.join("model.va")
                    } else {
                        deck.clone()
                    })
                    .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
                    .output()
                    .unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(if command == "compile-va" { 1 } else { 65 }),
                    "{output:?}"
                );
                let stderr = String::from_utf8(output.stderr).unwrap();
                let stdout = String::from_utf8(output.stdout).unwrap();
                assert!(!stderr.contains("at offset"), "{stderr}");
                assert!(!stdout.contains("at offset"), "{stdout}");
                if format == "text" {
                    assert!(
                        format!("{stdout}{stderr}").contains(&format!("child.va:{line}:")),
                        "{stdout}{stderr}"
                    );
                    continue;
                }
                let fatal: serde_json::Value = serde_json::from_str(&stderr).unwrap();
                let report: serde_json::Value = if command == "check" {
                    serde_json::from_str(&stdout).unwrap()
                } else if command == "run" {
                    common::read_json(&summary)
                } else {
                    serde_json::Value::Null
                };
                let diagnostic = if command == "check" {
                    assert_eq!(report["valid"], false);
                    assert_eq!(report["errors"].as_array().unwrap().len(), 1, "{report}");
                    &report["errors"][0]["diagnostic"]
                } else {
                    let diagnostics = fatal["error"]["diagnostics"].as_array().unwrap();
                    assert_eq!(diagnostics.len(), 1, "{fatal}");
                    if command == "run" {
                        assert_eq!(
                            report["runs"][0]["error_details"]["diagnostics"],
                            fatal["error"]["diagnostics"]
                        );
                    }
                    &diagnostics[0]
                };
                assert_eq!(diagnostic["phase"], phase);
                assert_eq!(diagnostic["line"], line);
                assert_eq!(
                    std::path::Path::new(diagnostic["path"].as_str().unwrap())
                        .canonicalize()
                        .unwrap(),
                    child.canonicalize().unwrap()
                );
                let start = diagnostic["byte_start"].as_u64().unwrap() as usize;
                let end = diagnostic["byte_end"].as_u64().unwrap() as usize;
                assert!(source[start..end].contains(token), "{diagnostic}");
            }
        }
    }
}

#[test]
fn preprocessor_failures_keep_original_include_locations() {
    let (root, deck) = fixture("preprocessor_failure_locations");
    let child = root.join("child.va");
    std::fs::write(&child, "// invalid conditional\n`else\n").unwrap();
    for command in ["run", "check", "compile-va"] {
        let mut process = Command::new(env!("CARGO_BIN_EXE_rspice"));
        process.args(["--quiet", "--error-format", "json", command]);
        if command == "check" {
            process.arg("--json");
        }
        let output = process
            .arg(if command == "compile-va" {
                root.join("model.va")
            } else {
                deck.clone()
            })
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if command == "compile-va" { 1 } else { 65 }),
            "{output:?}"
        );
        let document: serde_json::Value = serde_json::from_slice(if command == "check" {
            &output.stdout
        } else {
            &output.stderr
        })
        .unwrap();
        let diagnostic = if command == "check" {
            &document["errors"][0]["diagnostic"]
        } else {
            &document["error"]["diagnostics"][0]
        };
        assert_eq!(diagnostic["code"], "VA-INPUT-PREPROCESS", "{document}");
        assert_eq!(diagnostic["line"], 2);
        assert_eq!(diagnostic["column"], 1);
        assert!(diagnostic["byte_start"].is_null());
        assert_eq!(
            std::path::Path::new(diagnostic["path"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            child.canonicalize().unwrap()
        );
    }
}

#[test]
fn control_and_parallel_step_failures_retain_compiler_metadata() {
    for mode in ["control", "step"] {
        let (root, deck) = fixture(&format!("fatal_{mode}_compiler_locations"));
        let child = root.join("child.va");
        std::fs::write(&child, "// model\nmodule chatty(p,n);\ninout p,n; electrical p,n;\nanalog I(p,n) <+ @;\nendmodule\n").unwrap();
        let source = std::fs::read_to_string(&deck).unwrap();
        std::fs::write(
            &deck,
            source.replace(
                ".op\n.op",
                if mode == "control" {
                    ".control\nop\n.endc"
                } else {
                    ".param gain=1\n.step param gain list 1 2\n.op"
                },
            ),
        )
        .unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_rspice"));
        process.args([
            "--quiet",
            "--log-level",
            "off",
            "--error-format",
            "json",
            "run",
        ]);
        if mode == "step" {
            process.args(["--jobs", "2"]);
        }
        let output = process
            .arg(&deck)
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(65), "{output:?}");
        let document: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        let diagnostics = document["error"]["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1, "{document}");
        assert_eq!(diagnostics[0]["line"], 4);
        assert_eq!(
            std::path::Path::new(diagnostics[0]["path"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            child.canonicalize().unwrap()
        );
    }
}

/// An analog `$strobe` prints once per accepted point on standard output, and
/// a severity task reports where it was written on standard error; neither
/// prints from a Newton iteration the solver went past.
#[test]
fn analog_output_tasks_print_once_per_accepted_point() {
    let root = common::test_dir("analog_output_tasks");
    std::fs::write(
        root.join("printer.va"),
        "module printer(a);\ninout a; electrical a;\nanalog begin\n V(a) <+ 1.5;\n $strobe(\"STROBE V(a)=%g\", V(a));\n $warning(\"careful at %g\", V(a));\nend\nendmodule\n",
    )
    .unwrap();
    let deck = root.join("strobe.cir");
    std::fs::write(
        &deck,
        "Analog output\n.hdl \"printer.va\"\nX1 a printer\nRa a 0 1k\n.op\n.end\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("run")
        .arg(&deck)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.matches("STROBE V(a)=1.5\n").count(), 1, "{stdout}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.matches("careful at 1.5").count(), 1, "{stderr}");
    assert!(stderr.contains("printer.va:6, X1)"), "{stderr}");
    assert!(!stderr.contains("VA-SEM-NO-EFFECT-SYSTEM-TASK"), "{stderr}");
}

/// A model's `$finish` names its instance, file, line and time, and the
/// transient headline says the run ended before the requested stop.
#[test]
fn analog_finish_reports_its_caller_and_the_early_end() {
    let root = common::test_dir("analog_finish_report");
    std::fs::write(
        root.join("finish.va"),
        "module finish_t(a);\ninout a; electrical a;\nanalog begin\n V(a) <+ 1;\n if ($abstime > 5n) $finish;\nend\nendmodule\n",
    )
    .unwrap();
    let deck = root.join("finish.cir");
    std::fs::write(
        &deck,
        "Analog finish\n.hdl \"finish.va\"\nX1 a finish_t\nRa a 0 1k\n.tran 1n 20n\n.end\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("run")
        .arg(&deck)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.contains("Transient complete"), "{stdout}");
    assert!(
        stdout.contains("Transient ended early at 5.") && stdout.contains("of the requested 20 ns"),
        "{stdout}"
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr.matches("finished by $finish at 5.").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("finish.va:5, X1)"), "{stderr}");
}

#[test]
fn analog_control_tasks_report_status_and_keep_the_last_sample() {
    let root = common::test_dir("analog_control_tasks");
    std::fs::write(
        root.join("task_probe.va"),
        include_str!("../../../tests/verilog/ams/examples/task_probe.va"),
    )
    .unwrap();
    for (timed, analysis, time) in [(0, ".op", "0 s"), (1, ".tran 100p 3n 0 100p", "1 ns")] {
        for (operation, status, task, ending, message) in [
            (0, 0, "", false, ""),
            (1, 0, "stopped by $stop", true, ""),
            (2, 3, "$error", false, ": error-msg"),
            (3, 3, "$fatal", true, ": fatal-msg"),
        ] {
            let deck = include_str!("../../../tests/verilog/ams/examples/console.cir")
                .replace(
                    "operation=0 timed=1",
                    &format!("operation={operation} timed={timed}"),
                )
                .replace(".tran 100p 3n 0 100p", analysis);
            std::fs::write(root.join("probe.cir"), deck).unwrap();
            let result = Command::new(env!("CARGO_BIN_EXE_rspice"))
                .current_dir(root.path())
                .args([
                    "run",
                    "probe.cir",
                    "-f",
                    "csv",
                    "-o",
                    "probe.csv",
                    "--no-store",
                ])
                .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
                .output()
                .unwrap();
            assert_eq!(result.status.code(), Some(status), "{result:?}");
            let stdout = String::from_utf8(result.stdout).unwrap();
            let stderr = String::from_utf8(result.stderr).unwrap();
            assert_eq!(
                stdout.matches("param=actual-text\n").count(),
                usize::from(operation == 0),
                "{stdout}"
            );
            if !task.is_empty() {
                let line = 11 + operation;
                let expected = format!("{task} at {time} (task_probe.va:{line}, X1){message}");
                assert_eq!(stderr.matches(&expected).count(), 1, "{stderr}");
            }
            let csv = std::fs::read_to_string(root.join("probe.csv")).unwrap();
            std::fs::remove_file(root.join("probe.csv")).unwrap();
            let sample = common::delimited_data_text(&csv, b',')
                .lines()
                .next_back()
                .unwrap()
                .split(',')
                .collect::<Vec<_>>();
            if timed == 0 {
                assert_eq!(sample[0], "V(A)");
            } else {
                assert_eq!(
                    stdout.contains("Transient ended early at 1 ns of the requested 3 ns"),
                    ending,
                    "{stdout}"
                );
                assert!(csv.starts_with("time,V(A),"));
                assert_eq!(
                    sample[0].parse::<f64>().unwrap(),
                    if ending { 1e-9 } else { 3e-9 }
                );
            }
            assert_eq!(sample[1].parse::<f64>().unwrap(), 0.75);
        }
    }
}

#[test]
fn documented_bus_example_runs_with_its_header_and_supply() {
    let root = common::test_dir("rotate_bus");
    let examples =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/verilog/ams/examples");
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&examples)
            .args(args)
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        result
    };
    let usage = run(&["compile-va", "-I", "include", "rotate.v", "--show-usage"]);
    let deck = std::fs::read_to_string(examples.join("rotate.cir")).unwrap();
    let card = deck.lines().find(|line| line.starts_with("X1 ")).unwrap();
    assert!(String::from_utf8(usage.stdout).unwrap().contains(card));
    let output = root.join("rotate.csv");
    run(&[
        "run",
        "-I",
        "include",
        "rotate.cir",
        "--no-store",
        "-f",
        "csv",
        "-o",
        output.to_str().unwrap(),
    ]);
    let csv = std::fs::read_to_string(output).unwrap();
    for (name, expected) in [
        ("V(Q_2)", 0.0),
        ("V(Q_1)", 0.0),
        ("V(Q_0)", 1.8 * 1000.0 / 1020.0),
    ] {
        let actual = *common::csv_column(&csv, name).last().unwrap();
        assert!((actual - expected).abs() < 1e-9, "{name}: {actual}");
    }
}

#[test]
fn sv_pwm_tracks_absolute_clock_edges_and_loaded_pin_voltage() {
    let root = common::test_dir("sv_pwm_load");
    std::fs::write(
        root.join("pwm.sv"),
        r#"`timescale 1ns/1ps
module pwm(input logic clk, rst, input logic [1:0] duty, output logic gate);
  logic [1:0] count;
  always @(posedge clk)
    if (rst) count <= '0;
    else count <= count + 1'b1;
  always @* gate = !rst && (count < duty);
endmodule"#,
    )
    .unwrap();
    for capacitive in [false, true] {
        let load = if capacitive { "C1 gate 0 51p" } else { "" };
        let deck = format!(
            r#"SV PWM load
.param vcc=1.8
.hdl "pwm.sv"
Vclk clk 0 pulse(0 1.8 4.5n 1n 1n 4n 10n)
Vrst rst 0 pulse(1.8 0 9.5n 1n 1n 100n 200n)
Vhi hi 0 1.8
Vlo lo 0 0
X1 clk rst hi lo gate pwm
R1 gate 0 1k
{load}
.tran 20p 62n 0 20p
.end"#
        );
        std::fs::write(root.join("pwm.cir"), deck).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .current_dir(&root)
            .args([
                "--isolated",
                "run",
                "pwm.cir",
                "--no-store",
                "-f",
                "csv",
                "-o",
                "pin.csv",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let csv = std::fs::read_to_string(root.join("pin.csv")).unwrap();
        let time = common::csv_column(&csv, "time");
        let gate = common::csv_column(&csv, "D(GATE)");
        let volts = common::csv_column(&csv, "V(GATE)");
        // Reset releases at 10 ns. Rising clock edges at 15, 25, 35 and
        // 45 ns advance the counter through 1, 2, 3 and 0. Duty is 2.
        let edges = [10.0, 25.0, 45.0];
        let high = 1.8 * 1000.0 / 1020.0;
        let mut transitions = Vec::new();
        for (i, &seconds) in time.iter().enumerate() {
            let ns = seconds * 1e9;
            if i > 0 && gate[i] != gate[i - 1] {
                transitions.push(ns);
            }
            // The 20 ohm driver in parallel with 1k gives exactly 1 ns
            // with 51 pF. Sum the three signed step responses.
            if capacitive {
                let step = |start: f64| -(start - ns).min(0.0).exp_m1();
                let expected = high * (step(10.0) - step(25.0) + step(45.0));
                assert!(
                    (volts[i] - expected).abs() < 1e-4,
                    "RC at {ns} ns: {}",
                    volts[i]
                );
            } else if edges.iter().all(|&edge| (ns - edge).abs() > 0.05) {
                let on = (10.0..25.0).contains(&ns) || ns >= 45.0;
                let expected = if on { high } else { 0.0 };
                assert_eq!(gate[i], u8::from(on) as f64);
                assert!(
                    (volts[i] - expected).abs() < 1e-9,
                    "pin at {ns} ns: {}",
                    volts[i]
                );
            }
        }
        assert!(time.last().is_some_and(|&t| t >= 61.99e-9));
        assert_eq!(transitions.len(), edges.len());
        for (edge, expected) in transitions.into_iter().zip(edges) {
            assert!(
                (edge - expected).abs() < 0.001,
                "{edge} ns vs {expected} ns"
            );
        }
    }
}

#[test]
fn analog_monitor_matches_accepted_string_and_integer_changes() {
    let root = common::test_dir("analog_monitor_strings");
    std::fs::write(
        root.join("watch.va"),
        r#"module watch(a);
inout a; electrical a;
integer k, fd;
string word, phase;
analog begin
    @(initial_step) begin
        fd = $fopen("watch.txt", "w");
        $monitor("watch %.17g %s %0d %s", $abstime, word, k, phase);
        $fmonitor(fd, "%.17g %s %s", V(a), word, phase);
    end
    word = V(a) < 0.35 ? "low" : "high";
    phase = V(a) < 0.55 ? "early" : "late";
    k = V(a) >= 0.7;
    I(a) <+ 0;
end
endmodule"#,
    )
    .unwrap();
    std::fs::write(root.join("watch.cir"),
        "Analog monitors\n.hdl \"watch.va\"\nV1 a 0 pwl(0 0 1n 1)\nX1 a watch\n.tran 100p 1n 0 100p\n.end\n"
    ).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .current_dir(root.path())
        .args([
            "run",
            "watch.cir",
            "-f",
            "csv",
            "-o",
            "data.csv",
            "--no-store",
        ])
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8(result.stdout).unwrap();
    let mut lines = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("watch "));
    let file = std::fs::read_to_string(root.join("watch.txt")).unwrap();
    let mut rows = file.lines();
    let csv = std::fs::read_to_string(root.join("data.csv")).unwrap();
    let mut previous = None;
    for (time, volts) in common::csv_column(&csv, "time")
        .into_iter()
        .zip(common::csv_column(&csv, "V(A)"))
    {
        let word = if volts < 0.35 { "low" } else { "high" };
        let phase = if volts < 0.55 { "early" } else { "late" };
        let value = i32::from(volts >= 0.7);
        let (number, text) = rows.next().unwrap().split_once(' ').unwrap();
        assert_eq!(number.parse::<f64>().unwrap(), volts);
        assert_eq!(text, format!("{word} {phase}"), "{file}");
        if previous.replace((word, phase, value)) != Some((word, phase, value)) {
            let (number, text) = lines.next().unwrap().split_once(' ').unwrap();
            assert_eq!(number.parse::<f64>().unwrap(), time);
            assert_eq!(text, format!("{word} {value} {phase}"), "{stdout}");
        }
    }
    assert_eq!(previous, Some(("high", "late", 1)));
    assert!(lines.next().is_none() && rows.next().is_none());
}

/// A contribution that evaluates to NaN is named by the file, line and text
/// it was written as, not only by an index the author never sees.
#[test]
fn a_non_finite_contribution_names_its_source_line() {
    let root = common::test_dir("non_finite_contribution_source");
    std::fs::write(
        root.join("sq.va"),
        "`include \"disciplines.vams\"\nmodule sq(p,n); inout p,n; electrical p,n;\nanalog I(p,n) <+ 1m*sqrt(V(p,n));\nendmodule\n",
    )
    .unwrap();
    let deck = root.join("sq.cir");
    std::fs::write(
        &deck,
        "Square root of a negative bias\n.hdl \"sq.va\"\nV1 a 0 -1\nR1 a b 1k\nX1 b 0 sq\n.op\n.end\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("run")
        .arg(&deck)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("contribution 0 (sq.va:3: I(p,n) <+ 1m*sqrt(V(p,n))"),
        "{stderr}"
    );
}

#[test]
fn module_selection_and_misspelled_masters_say_what_to_write() {
    let root = common::test_dir("module_selection_advice");
    let source = root.join("two.va");
    std::fs::write(
        &source,
        "`include \"disciplines.vams\"\n\
         module res(p,n);\ninout p,n; electrical p,n;\nparameter real r = 1k;\n\
         analog I(p,n) <+ V(p,n)/r;\nendmodule\n\
         module top(a,b);\ninout a,b; electrical a,b;\nres #(.r(2k)) r1 (a, b);\nendmodule\n",
    )
    .unwrap();
    let run = |name: &str, directive: &str, master: &str| {
        let deck = root.join(name);
        std::fs::write(
            &deck,
            format!("Module selection\n{directive}\nV1 a 0 2\nX1 a 0 {master}\n.op\n.end\n"),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["--log-level", "off", "run"])
            .arg(&deck)
            .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        (output.status.code(), stdout, stderr)
    };

    // Every module of a source is available and the instance names the one
    // it wants: 2 V across the 2 kOhm that `top` holds draws 1 mA.
    let (code, stdout, stderr) = run("instanced.cir", ".hdl \"two.va\"", "top");
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("I(V1) = -1.000000000e-3 A"), "{stdout}");

    // Two modules and no instance of either: the refusal said "select one
    // by name", naming neither the file nor how a deck selects, after
    // "Simulation complete".
    let (code, stdout, stderr) = run("unselected.cir", ".hdl \"two.va\"", "nothere");
    assert_eq!(code, Some(65), "{stdout}{stderr}");
    assert!(
        stderr.contains("two.va: [VA-MODULE-SELECTION]")
            && stderr.contains(
                "declares multiple modules: res, top; \
                 select one with module=<name> on the line that loads it"
            ),
        "{stderr}"
    );
    assert!(!stdout.contains("Simulation complete"), "{stdout}");

    let (code, stdout, stderr) = run("selected.cir", ".hdl \"two.va\" module=top", "top");
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("Simulation complete"), "{stdout}");

    // A misspelled master is refused as an undefined subcircuit, now with
    // the module it most likely means: one the directive selects, and one
    // only compiling the source finds.
    std::fs::write(
        root.join("one.va"),
        "`include \"disciplines.vams\"\nmodule okres(p,n);\ninout p,n; electrical p,n;\n\
         analog I(p,n) <+ V(p,n)/1k;\nendmodule\n",
    )
    .unwrap();
    for (directive, master, intended) in [
        (".hdl \"two.va\" module=res", "rse", "res"),
        (".hdl \"one.va\"", "okress", "okres"),
    ] {
        let (code, stdout, stderr) = run("misspelled.cir", directive, master);
        assert_eq!(code, Some(65), "{stdout}{stderr}");
        assert!(
            stderr.contains(&format!(
                "Subcircuit {} has not been defined for instance X1 (did you mean '{intended}'?)",
                master.to_ascii_uppercase()
            )),
            "{stderr}"
        );
        assert!(!stdout.contains("Simulation complete"), "{stdout}");
    }

    // compile-va names its own option.
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--log-level", "off", "compile-va"])
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("two.va: [VA-MODULE-SELECTION]")
            && stderr.contains("select one with --module <name>"),
        "{stderr}"
    );
}

/// Run one deck at the default log level against a private model cache.
fn run_deck(root: &common::TestDirectory, deck: &str) -> (String, String) {
    let path = root.join("deck.cir");
    std::fs::write(&path, deck).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("run")
        .arg(&path)
        .env("RSPICE_VERILOGA_CACHE_DIR", root.join("cache"))
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stdout}{stderr}");
    (stdout, stderr)
}

/// The value a `.op` listing prints for one signal.
fn listed(stdout: &str, signal: &str) -> Option<f64> {
    stdout.lines().find_map(|line| {
        let (name, value) = line.trim().split_once(" = ")?;
        (name == signal).then(|| value.split_whitespace().next()?.parse().ok())?
    })
}

/// A junction driven by 1 mA through `limexp`, with and without `pnjlim`,
/// settles where its current balances the source: Vt ln(1 + 1 mA / Is).
/// The linear presolve parks the node at a megavolt, far past the knee, and
/// the operating point has to come back from there. Coming back takes the
/// convergence aids, which is progress the listing does not warn about.
#[test]
fn a_limexp_junction_driven_far_past_its_knee_balances_its_current() {
    let root = common::test_dir("limexp_junction");
    let vt = 1.380649e-23 * 300.15 / 1.602176634e-19;
    let expected = vt * (1.0e-3 / 1.0e-14 + 1.0_f64).ln();
    for limited in [false, true] {
        let voltage = if limited {
            "vd = $limit(V(a, c), \"pnjlim\", $vt, vcrit);"
        } else {
            "vd = V(a, c);"
        };
        std::fs::write(
            root.join("junction.va"),
            format!(
                "`include \"constants.vams\"\n`include \"disciplines.vams\"\n\
module junction(a, c); inout a, c; electrical a, c; real vd, vcrit;\n\
analog begin\n\
  vcrit = $vt * ln($vt / (`M_SQRT2 * 1.0e-14));\n\
  {voltage}\n\
  I(a, c) <+ 1.0e-14 * (limexp(vd / $vt) - 1.0);\n\
end\nendmodule\n"
            ),
        )
        .unwrap();
        let (stdout, stderr) = run_deck(
            &root,
            ".title limexp junction\n.hdl \"junction.va\"\nI1 0 a DC 1m\nX1 a 0 junction\n.op\n.end\n",
        );
        let voltage = listed(&stdout, "V(A)").unwrap_or_else(|| panic!("V(A) listed: {stdout}"));
        assert!(
            (voltage - expected).abs() <= 1.0e-6 * expected,
            "limited={limited}: V(A) = {voltage} V, expected {expected} V\n{stdout}{stderr}"
        );
        assert!(!stderr.contains("WARN"), "limited={limited}: {stderr}");
    }
}

/// A branch the module names lists its current, in amperes; an unknown the
/// module never named is not listed.
#[test]
fn an_operating_point_lists_named_branch_currents_and_hides_the_rest() {
    let root = common::test_dir("instance_unknowns");
    std::fs::write(
        root.join("unknowns.va"),
        "`include \"disciplines.vams\"\n\
module unknowns(p, n, s); inout p, n, s; electrical p, n, s; electrical mid;\n\
branch (p, mid) b1; branch (mid, n) b2;\n\
analog begin\n\
  I(b1) <+ V(b1) / 1k;\n\
  V(b2) <+ 2.0 * I(b2);\n\
  V(s) <+ 1.0 * I(<p>);\n\
end\nendmodule\n",
    )
    .unwrap();
    let (stdout, stderr) = run_deck(
        &root,
        ".title unknowns\n.hdl \"unknowns.va\"\nV1 a 0 DC 1\nX1 a 0 s unknowns\n.op\n.end\n",
    );
    let current = 1.0 / 1002.0;
    let line = stdout
        .lines()
        .find(|line| line.trim().starts_with("I(X1:b2) = "))
        .unwrap_or_else(|| panic!("I(X1:b2) listed: {stdout}"));
    assert!(line.trim_end().ends_with(" A"), "{line}");
    let value = listed(&stdout, "I(X1:b2)").unwrap();
    assert!((value - current).abs() <= 1.0e-9 * current, "{line}");
    assert!(!stdout.contains("V(X1:b2)"), "{stdout}");
    assert!(!stdout.contains("__"), "{stdout}");
    assert!(!stderr.contains("WARN"), "{stderr}");
}

/// Mextram's self-heating node swings by a hundred kilovolts within two Newton
/// steps of the linear presolve, where a linear solve fails its accuracy check
/// and GMIN stepping takes over and converges. The rescue is not a warning.
#[test]
fn a_mextram_operating_point_rescued_by_gmin_stepping_prints_no_warning() {
    let root = common::test_dir("mextram_rescue");
    let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../models/veriloga/cmc/505p5p0_va/bjt505t.va");
    let model = model.display().to_string().replace('\\', "/");
    let (stdout, stderr) = run_deck(
        &root,
        &format!(
            ".title mextram self-heating\n.hdl \"{model}\"\nVCC vcc 0 DC 2\nRL vcc c 1k\n\
VB b 0 DC 0.75\nX1 c b 0 0 dt bjt505t_va\nRT dt 0 1G\n.op\n.end\n"
        ),
    );
    assert!(listed(&stdout, "V(C)").is_some(), "{stdout}");
    assert!(!stderr.contains("WARN"), "{stderr}");
}
