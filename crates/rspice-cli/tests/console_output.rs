//! Real disconnected pipes exercise command error paths without timing races.
mod common;

use std::path::Path;
use std::process::{Command, Stdio};

fn closed_stdout(directory: &Path, args: &[&str]) -> std::process::Output {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--error-format", "json"])
        .args(args)
        .current_dir(directory)
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

fn assert_io_error(output: &std::process::Output) {
    assert_eq!(output.status.code(), Some(74), "{output:?}");
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["category"], "io");
    assert_eq!(error["error"]["path"], "stdout");
}

#[test]
fn inspection_and_check_reports_propagate_broken_pipes_in_both_formats() {
    let directory = common::test_dir("inspection_pipe");
    std::fs::write(
        directory.join("deck.cir"),
        "Output test\nV1 in 0 1\nR1 in 0 1k\n.end\n",
    )
    .unwrap();
    for args in [
        vec!["info", "deck.cir"],
        vec!["info", "deck.cir", "--json"],
        vec!["check", "deck.cir"],
        vec!["check", "deck.cir", "--json"],
    ] {
        assert_io_error(&closed_stdout(&directory, &args));
    }
    std::fs::write(directory.join("bad.cir"), "Bad deck\nR1 in\n.end\n").unwrap();
    assert_io_error(&closed_stdout(&directory, &["check", "bad.cir", "--json"]));
}

#[test]
fn health_and_completion_reports_propagate_broken_pipes() {
    let directory = common::test_dir("health_pipe");
    for args in [
        vec!["health", "--mode", "liveness"],
        vec!["health", "--json"],
        vec!["completions", "bash"],
        vec!["completions", "powershell"],
    ] {
        assert_io_error(&closed_stdout(&directory, &args));
    }
    std::fs::write(
        directory.join("tiny.toml"),
        "[resources]\nmax_netlist_bytes=1\n",
    )
    .unwrap();
    assert_io_error(&closed_stdout(
        &directory,
        &["--config", "tiny.toml", "health", "--json"],
    ));
}

#[test]
fn simulation_output_failures_preserve_existing_artifacts() {
    let directory = common::test_dir("simulation_pipe");
    std::fs::write(
        directory.join("deck.cir"),
        "Output test\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n",
    )
    .unwrap();
    std::fs::write(directory.join("result.csv"), "Existing output").unwrap();
    assert_io_error(&closed_stdout(
        &directory,
        &["run", "deck.cir", "-f", "csv", "-o", "result.csv"],
    ));
    assert_eq!(
        std::fs::read_to_string(directory.join("result.csv")).unwrap(),
        "Existing output"
    );

    // A summary is published after the completed simulation's artifacts. Its
    // write failure is an I/O failure and must not erase those valid results.
    // The prior *reports* belong to a separate, rollback-capable transaction.
    let reports = ["time.json", "measurements.json", "checks.xml"];
    for name in reports {
        std::fs::write(directory.join(name), name).unwrap();
    }
    assert_io_error(&closed_stdout(
        &directory,
        &[
            "--quiet",
            "run",
            "deck.cir",
            "-f",
            "csv",
            "-o",
            "result.csv",
            "--timings",
            "time.json",
            "--meas-file",
            "measurements.json",
            "--report-format",
            "junit",
            "--report-file",
            "checks.xml",
            "--summary",
            "-",
        ],
    ));
    for name in reports {
        assert_eq!(std::fs::read_to_string(directory.join(name)).unwrap(), name);
    }
    assert!(
        std::fs::read_to_string(directory.join("result.csv"))
            .unwrap()
            .contains("V(IN),")
    );
}

#[test]
fn stdout_tables_are_byte_identical_to_files_without_a_dash_file_or_store() {
    let directory = common::test_dir("tables with spaces Ω");
    for analysis in [".op", ".tran 100n 1u", ".dc V1 0 1 0.2", ".ac lin 4 1k 4k"] {
        std::fs::write(
            directory.join("déck 1.cir"),
            format!("* stream\nV1 out 0 DC 1 AC 1\nR1 out 0 1k\n{analysis}\n.end\n"),
        )
        .unwrap();
        for format in ["csv", "tsv"] {
            let run = |path: &str| {
                Command::new(env!("CARGO_BIN_EXE_rspice"))
                    .args([
                        "run",
                        "déck 1.cir",
                        "-o",
                        path,
                        "-f",
                        format,
                        "--summary",
                        "résumé.json",
                        "--no-store",
                    ])
                    .current_dir(&directory)
                    .output()
                    .unwrap()
            };
            let file = run("./-");
            assert!(file.status.success(), "{file:?}");
            let expected = std::fs::read(directory.join("-")).unwrap();
            std::fs::remove_file(directory.join("-")).unwrap();
            let stream = run("-");
            assert!(stream.status.success(), "{stream:?}");
            assert!(!expected.is_empty());
            assert_eq!(stream.stdout, expected, "{analysis} {format}");
            let summary = common::read_json(&directory.join("résumé.json"));
            assert_eq!(summary["outputs"], serde_json::json!(["-"]));
            assert_eq!(summary["stores"], serde_json::json!([]));
            for name in ["-", "-.rsr", "-.hdl.log"] {
                assert!(!directory.join(name).exists(), "{name}");
            }
            assert_io_error(&closed_stdout(
                &directory,
                &["run", "déck 1.cir", "-o", "-", "-f", format],
            ));
        }
    }
}

#[test]
fn reject_competing_or_multi_table_streams_before_any_publication() {
    let directory = common::test_dir("multiple_tables");
    for (body, extra) in [
        (".op", &["--summary", "-"][..]),
        (".op", &["--meas-file", "-"]),
        (".op", &["--report-format", "junit", "--report-file", "-"]),
        (".op\n.tran 1n 9n", &[]),
        (".tran 1n 9n\n.fft v(out)", &[]),
        (".step param r 1 2 1\n.op", &[]),
        (".control\nop\nprint v(out)\n.endc", &[]),
        (".op\n.alter second\nV1 out 0 2", &[]),
    ] {
        std::fs::write(
            directory.join("deck.cir"),
            format!("* reject\n.param r=1\nV1 out 0 1\nR1 out 0 1k\n{body}\n.end\n"),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(["run", "deck.cir", "-o", "-", "-f", "csv"])
            .args(extra)
            .current_dir(&directory)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{body}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("stdout"),
            "{output:?}"
        );
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    }
}

#[test]
fn quiet_bench_output_propagates_a_broken_pipe_even_without_a_later_console_write() {
    let dir = common::test_dir("hdl_pipe");
    std::fs::write(
        dir.join("mixed.cir"),
        include_str!("fixtures/cli_release/mixed.cir"),
    )
    .unwrap();
    std::fs::write(
        dir.join("talker.va"),
        include_str!("fixtures/cli_release/talker.va"),
    )
    .unwrap();
    std::fs::write(dir.join("prior.json"), "previous").unwrap();
    let out = closed_stdout(&dir, &["run", "mixed.cir", "-q", "--summary", "prior.json"]);
    assert_io_error(&out);
    assert_eq!(
        std::fs::read_to_string(dir.join("prior.json")).unwrap(),
        "previous"
    );
}

#[test]
fn machine_timing_and_hdl_records_leave_the_payload_parseable() {
    let directory = common::test_dir("machine_streams");
    std::fs::write(
        directory.join("mixed.cir"),
        include_str!("fixtures/cli_release/mixed.cir"),
    )
    .unwrap();
    let code = include_str!("fixtures/cli_release/talker.va").replace(
        "$display(\"t=%0t\", $time);",
        "$display(\"hello\"); $error(\"failed check\");",
    );
    std::fs::write(directory.join("talker.va"), code).unwrap();
    for payload in [&["--summary", "-"][..], &["-o", "-", "-f", "csv"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args([
                "--error-format",
                "json",
                "run",
                "mixed.cir",
                "--timings",
                "-",
            ])
            .args(payload)
            .current_dir(&directory)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let records: Vec<serde_json::Value> = std::str::from_utf8(&output.stderr)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let error = records.last().unwrap();
        assert_eq!(error["error"]["category"], "verification");
        assert!(records.iter().all(|r| r["run_id"] == error["run_id"]));
        assert!(
            records
                .iter()
                .any(|r| r["schema"] == "rspice.timings"
                    && r["timings"]["run_id"] == error["run_id"])
        );
        for message in ["hello", "failed check"] {
            assert!(
                records.iter().any(|r| r["diagnostic"]["code"] == "hdl"
                    && r["diagnostic"]["message"]
                        .as_str()
                        .unwrap()
                        .contains(message)),
                "{records:?}"
            );
        }
        if payload[0] == "--summary" {
            let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(doc["accepted"], false);
            assert_eq!(doc["run_id"], error["run_id"]);
        } else {
            assert!(output.stdout.starts_with(b"time,"), "{output:?}");
        }
        assert!(!directory.join("-.hdl.log").exists());
    }
}

#[test]
fn authored_control_print_propagates_broken_pipe_without_publishing_partial_results() {
    let directory = common::test_dir("control_pipe");
    std::fs::write(
        directory.join("deck.cir"),
        "Output test\nV1 in 0 1\nR1 in 0 1k\n.control\nop\nprint v(in)\n.endc\n.end\n",
    )
    .unwrap();
    let output = closed_stdout(
        &directory,
        &[
            "--quiet",
            "run",
            "deck.cir",
            "-f",
            "json",
            "-o",
            "result.json",
        ],
    );
    assert_io_error(&output);
    assert!(!directory.join("result.op-001.json").exists());
    assert!(!directory.join("result.control-001.json").exists());
}

#[test]
fn help_and_version_propagate_stdout_failures() {
    let directory = common::test_dir("help_pipe");
    for args in [vec!["--help"], vec!["--version"], vec!["run", "--help"]] {
        assert_io_error(&closed_stdout(&directory, &args));
    }
}

#[test]
fn closed_stderr_preserves_the_primary_exit_status() {
    let directory = common::test_dir("diagnostic_pipe");
    std::fs::write(
        directory.join("warning.cir"),
        "Warning\n.option foobar=1\nR1 in 0 1k\n.end\n",
    )
    .unwrap();
    for (args, expected) in [
        (vec!["info", "missing.cir"], 66),
        (vec!["--error-format", "json", "info", "missing.cir"], 66),
        (vec!["invalid-command"], 2),
        (vec!["--error-format", "json", "invalid-command"], 2),
        (vec!["info", "warning.cir"], 0),
        (vec!["--error-format", "json", "info", "warning.cir"], 0),
    ] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
            .args(args)
            .current_dir(&directory)
            .stderr(writer)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
    }

    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--error-format", "json", "health", "--json"])
        .current_dir(&directory)
        .stdout(writer.try_clone().unwrap())
        .stderr(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(74), "{output:?}");
}

#[test]
fn comparison_conversion_and_compilation_propagate_broken_pipes() {
    let directory = common::test_dir("artifact_pipe");
    std::fs::write(directory.join("result.csv"), "time,V(out)\n0,0\n1,1\n").unwrap();
    std::fs::write(directory.join("golden.csv"), "time,V(out)\n0,0\n1,1\n").unwrap();
    for json in [false, true] {
        let mut args = vec!["compare", "result.csv", "golden.csv"];
        if json {
            args.push("--json");
        }
        assert_io_error(&closed_stdout(&directory, &args));
    }
    std::fs::write(directory.join("converted.csv"), "Existing output").unwrap();
    assert_io_error(&closed_stdout(
        &directory,
        &["convert", "result.csv", "converted.csv", "--to", "csv"],
    ));
    assert_eq!(
        std::fs::read_to_string(directory.join("converted.csv")).unwrap(),
        "Existing output"
    );
    std::fs::write(directory.join("model.va"), "module resistor(p,n); inout p,n; electrical p,n; parameter real r=1000; analog I(p,n) <+ V(p,n)/r; endmodule\n").unwrap();
    assert_io_error(&closed_stdout(&directory, &["compile-va", "model.va"]));
}

// ---------------------------------------------------------------------------
// The HDL console
// ---------------------------------------------------------------------------

/// A mixed deck whose HDL half prints, reads a plusarg, reports an error and
/// finishes at level 1.
fn hdl_console_deck(directory: &Path, options: &str) {
    std::fs::write(
        directory.join("talker.va"),
        "`timescale 1ns/1ns\n\
         module talker(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 integer value;\n\
         \x20 initial begin\n\
         \x20   value = 0;\n\
         \x20   #2 $display(\"checking\");\n\
         \x20   if ($value$plusargs(\"N=%d\", value)) $display(\"n=%0d\", value);\n\
         \x20   #3 $error(\"mismatch %0d\", 7);\n\
         \x20   #1 $finish(1);\n\
         \x20 end\n\
         \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
         endmodule\n",
    )
    .unwrap();
    std::fs::write(
        directory.join("talker.cir"),
        format!(
            "* HDL console\nx1 p 0 talker\nrp p 0 1k\n.va \"talker.va\" talker\n{options}.tran 1n 20n\n.end\n"
        ),
    )
    .unwrap();
}

fn rspice_in(directory: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(args)
        .current_dir(directory)
        .env_remove("RSPICE_OUTPUT_FORMAT")
        .output()
        .unwrap()
}

/// Design text goes to stdout as it is released; the severity report and the
/// level-1 finish notice go to stderr with their time, line and scope; the
/// command-line plusarg reaches `$value$plusargs`; and a run that publishes
/// a result also publishes the transcript beside it.
#[test]
fn hdl_text_reaches_stdout_and_reports_reach_stderr() {
    let directory = common::test_dir("hdl_console");
    hdl_console_deck(&directory, "");
    let output = rspice_in(
        &directory,
        &["run", "talker.cir", "-f", "csv", "-o", "out.csv", "+N=5"],
    );
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("checking\nn=5\n"), "{stdout}");
    assert!(
        stderr.contains("$error at 5 ns (") && stderr.contains("talker.va:10, x1): mismatch 7"),
        "{stderr}"
    );
    assert!(stderr.contains("finished by $finish at 6 ns ("), "{stderr}");
    let transcript = std::fs::read_to_string(directory.join("out.hdl.log")).unwrap();
    assert!(
        transcript.starts_with("checking\nn=5\n$error at 5 ns"),
        "{transcript}"
    );
}

/// When stdout carries the JSON summary, design text moves to stderr, and the
/// deck's plusargs come after the command line's.
#[test]
fn hdl_text_moves_to_stderr_when_stdout_is_a_payload() {
    let directory = common::test_dir("hdl_payload");
    hdl_console_deck(&directory, ".options hdl_plusargs='+N=9'\n");
    let output = rspice_in(
        &directory,
        &["--quiet", "run", "talker.cir", "--summary", "-"],
    );
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let summary: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("stdout is the summary alone: {error}: {output:?}"));
    assert_eq!(summary["passed"], false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("checking\nn=9\n"), "{stderr}");
    let output = rspice_in(&directory, &["--quiet", "run", "talker.cir", "+N=4"]);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("n=4\n"),
        "the command line precedes the deck: {output:?}"
    );
}

/// A stray positional is not a plusarg.
#[test]
fn a_stray_positional_is_not_a_plusarg() {
    let directory = common::test_dir("hdl_stray_positional");
    hdl_console_deck(&directory, "");
    let output = rspice_in(&directory, &["--quiet", "run", "talker.cir", "N=4"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}

/// IEEE 1364-2005 section 15: `--hdl-timing-checks` and `.options
/// hdl_timing_checks` run a deck's HDL timing checks or leave them out. `d`
/// changes 1 before `c` rises at 2, inside the setup limit of 3, so the
/// check's notifier goes from `x` to 0 at 2 (section 15.5); left out, it
/// never changes. The values are the LRM's closed form.
#[test]
fn hdl_timing_checks_runs_or_leaves_out_timing_checks() {
    let directory = common::test_dir("hdl_timing_checks");
    std::fs::write(
        directory.join("stamp.va"),
        "`timescale 1ns/1ns\n\
         module chk(input d, input c);\n\
         \x20 reg ntf;\n\
         \x20 specify $setup(d, posedge c, 3, ntf); endspecify\n\
         \x20 always @(ntf) $display(\"ntf=%b t=%0t\", ntf, $time);\n\
         endmodule\n\
         module stamp(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 reg d, c;\n\
         \x20 chk u(d, c);\n\
         \x20 initial begin d = 0; c = 0; #1 d = 1; #1 c = 1; end\n\
         \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
         endmodule\n",
    )
    .unwrap();
    let deck = |options: &str| {
        std::fs::write(
            directory.join("stamp.cir"),
            format!(
                "* timing checks\nx1 p 0 stamp\nrp p 0 1k\n.va \"stamp.va\" module=stamp\n{options}.tran 1n 6n\n.end\n"
            ),
        )
        .unwrap();
    };
    for (options, args, checked) in [
        ("", &[][..], true),
        ("", &["--hdl-timing-checks", "no"][..], false),
        (".options hdl_timing_checks=0\n", &[][..], false),
    ] {
        deck(options);
        let mut command = vec!["--quiet", "run", "stamp.cir"];
        command.extend(args);
        let output = rspice_in(&directory, &command);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{options}{args:?}: {output:?}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.contains("ntf=0 t=2\n"),
            checked,
            "{options}{args:?}: {stdout}"
        );
    }
}

/// IEEE 1364-2005 section 5.3: `--hdl-delay-select` and `.options
/// hdl_delay_select` choose which value of each min:typ:max expression a
/// deck's HDL module elaborates with, the command line over the deck; each
/// selection compiles the same file anew rather than reusing another's.
#[test]
fn hdl_delay_select_chooses_the_min_typ_or_max_value() {
    let directory = common::test_dir("hdl_delay_select");
    std::fs::write(
        directory.join("stamp.va"),
        "`timescale 1ns/1ns\n\
         module stamp(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 initial #(1:2:3) $display(\"t=%0t\", $time);\n\
         \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
         endmodule\n",
    )
    .unwrap();
    let deck = |options: &str| {
        std::fs::write(
            directory.join("stamp.cir"),
            format!(
                "* min:typ:max\nx1 p 0 stamp\nrp p 0 1k\n.va \"stamp.va\" stamp\n{options}.tran 1n 5n\n.end\n"
            ),
        )
        .unwrap();
    };
    for (options, args, expected) in [
        ("", &[][..], "t=2\n"),
        ("", &["--hdl-delay-select", "max"][..], "t=3\n"),
        (".options hdl_delay_select=min\n", &[][..], "t=1\n"),
        (
            ".options hdl_delay_select=min\n",
            &["--hdl-delay-select", "max"][..],
            "t=3\n",
        ),
    ] {
        deck(options);
        let mut command = vec!["--quiet", "run", "stamp.cir"];
        command.extend(args);
        let output = rspice_in(&directory, &command);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{options}{args:?}: {output:?}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(expected), "{options}{args:?}: {stdout}");
    }
}

/// IEEE 1364-2005 section 14: `--hdl-path-delays` and `.options
/// hdl_path_delays` keep a deck's HDL module paths or leave them out. The
/// path delays `y` 3 after `a`; left out, `y` follows `a` at once.
#[test]
fn hdl_path_delays_keeps_or_leaves_out_module_paths() {
    let directory = common::test_dir("hdl_path_delays");
    std::fs::write(
        directory.join("stamp.va"),
        "`timescale 1ns/1ns\n\
         module buf_p(output y, input a);\n\
         \x20 assign y = a;\n\
         \x20 specify (a => y) = 3; endspecify\n\
         endmodule\n\
         module stamp(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 reg a;\n\
         \x20 wire y;\n\
         \x20 buf_p u(y, a);\n\
         \x20 initial begin a = 0; #1 a = 1; end\n\
         \x20 always @(y) $display(\"y=%b t=%0t\", y, $time);\n\
         \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
         endmodule\n",
    )
    .unwrap();
    let deck = |options: &str| {
        std::fs::write(
            directory.join("stamp.cir"),
            format!(
                "* path delays\nx1 p 0 stamp\nrp p 0 1k\n.va \"stamp.va\" module=stamp\n{options}.tran 1n 6n\n.end\n"
            ),
        )
        .unwrap();
    };
    for (options, args, expected) in [
        ("", &[][..], "y=1 t=4\n"),
        ("", &["--hdl-path-delays", "no"][..], "y=1 t=1\n"),
        (".options hdl_path_delays=0\n", &[][..], "y=1 t=1\n"),
    ] {
        deck(options);
        let mut command = vec!["--quiet", "run", "stamp.cir"];
        command.extend(args);
        let output = rspice_in(&directory, &command);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{options}{args:?}: {output:?}"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(expected), "{options}{args:?}: {stdout}");
    }
}

/// A design's relative file names resolve against the
/// deck's directory, or `--hdl-run-dir`; a write that would leave that
/// directory fails as `$fopen` failures do (0, with a located warning) unless
/// the run passes `--hdl-unrestricted-io`.
#[test]
fn hdl_files_resolve_against_the_run_directory_and_stay_inside_it() {
    let root = common::test_dir("hdl_files");
    let deck = root.join("deck");
    std::fs::create_dir_all(deck.join("sub")).unwrap();
    std::fs::write(
        deck.join("writer.va"),
        "`timescale 1ns/1ns\n\
         module writer(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 integer fd, up;\n\
         \x20 initial begin\n\
         \x20   fd = $fopen(\"out.txt\", \"w\");\n\
         \x20   $fdisplay(fd, \"hello %0d\", 5);\n\
         \x20   $fclose(fd);\n\
         \x20   up = $fopen(\"../escape.txt\", \"w\");\n\
         \x20   $display(\"escape=%0d\", up != 0);\n\
         \x20   if (up != 0) $fclose(up);\n\
         \x20 end\n\
         \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
         endmodule\n",
    )
    .unwrap();
    std::fs::write(
        deck.join("writer.cir"),
        "* HDL files\nx1 p 0 writer\nrp p 0 1k\n.va \"writer.va\" writer\n.tran 1n 5n\n.end\n",
    )
    .unwrap();
    // From the root: the deck's directory is the run directory.
    let output = rspice_in(&root, &["--quiet", "run", "deck/writer.cir"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(deck.join("out.txt")).unwrap(),
        "hello 5\n"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("escape=0\n"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("outside the run directory") && stderr.contains("writer.va:10"),
        "{stderr}"
    );
    assert!(!root.join("escape.txt").exists());

    let output = rspice_in(
        &root,
        &[
            "--quiet",
            "run",
            "deck/writer.cir",
            "--hdl-run-dir",
            "deck/sub",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(deck.join("sub").join("out.txt")).unwrap(),
        "hello 5\n"
    );
    // `deck/sub/../escape.txt` is `deck/escape.txt`, outside `deck/sub`.
    assert!(!deck.join("escape.txt").exists());

    let output = rspice_in(
        &root,
        &["--quiet", "run", "deck/writer.cir", "--hdl-unrestricted-io"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("escape=1\n"));
    assert!(root.join("escape.txt").exists());
}

/// `.options hdl_rundir` written on Windows names the same directory on every
/// host: a backslash separates its directories, as in an `.include`, and the
/// quoted string keeps it, a trailing one included.
#[test]
fn a_backslash_in_hdl_rundir_separates_directories() {
    let root = common::test_dir("hdl_rundir_backslash");
    std::fs::create_dir_all(root.join("runs").join("x")).unwrap();
    std::fs::write(
        root.join("logger.va"),
        "`timescale 1ns/1ns\n\
         module logger(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 integer fd;\n\
         \x20 initial begin\n\
         \x20   fd = $fopen(\"log.txt\", \"w\");\n\
         \x20   $fdisplay(fd, \"logged %0d\", 3);\n\
         \x20   $fclose(fd);\n\
         \x20 end\n\
         \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
         endmodule\n",
    )
    .unwrap();
    for rundir in [r"runs\x", r"runs\x\", r".\runs\x"] {
        std::fs::write(
            root.join("logger.cir"),
            format!(
                "* HDL run directory\nx1 p 0 logger\nrp p 0 1k\n.va \"logger.va\" logger\n\
                 .options hdl_rundir=\"{rundir}\"\n.tran 1n 5n\n.end\n"
            ),
        )
        .unwrap();
        let log = root.join("runs").join("x").join("log.txt");
        let _ = std::fs::remove_file(&log);
        let output = rspice_in(&root, &["--quiet", "run", "logger.cir"]);
        assert_eq!(output.status.code(), Some(0), "{rundir}: {output:?}");
        assert_eq!(
            std::fs::read_to_string(&log).ok().as_deref(),
            Some("logged 3\n"),
            "{rundir}: {output:?}"
        );
        assert!(!root.join("runsx").exists(), "{rundir}");
        assert!(!root.join("log.txt").exists(), "{rundir}");
    }
}

/// A write to the standard-error descriptor (IEEE 1364-2005 section 17.2.1)
/// reaches stderr and the transcript, never stdout; the standard-output
/// descriptor's write stays on stdout.
#[test]
fn hdl_writes_to_the_stderr_descriptor_reach_stderr() {
    let directory = common::test_dir("hdl_stderr");
    std::fs::write(
        directory.join("teller.va"),
        "`timescale 1ns/1ns\n\
         module teller(p, n);\n\
         \x20 inout p, n;\n\
         \x20 electrical p, n;\n\
         \x20 initial begin\n\
         \x20   $fdisplay(32'h8000_0001, \"to stdout\");\n\
         \x20   $fdisplay(32'h8000_0002, \"to stderr %0d\", 7);\n\
         \x20   $fwrite(32'h8000_0002, \"no newline\");\n\
         \x20 end\n\
         \x20 analog I(p, n) <+ V(p, n) / 1000.0;\n\
         endmodule\n",
    )
    .unwrap();
    std::fs::write(
        directory.join("teller.cir"),
        "* HDL stderr\nx1 p 0 teller\nrp p 0 1k\n.va \"teller.va\" teller\n.tran 1n 5n\n.end\n",
    )
    .unwrap();
    let output = rspice_in(
        &directory,
        &["run", "teller.cir", "-f", "csv", "-o", "out.csv"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("to stdout\n"), "{stdout}");
    assert!(!stdout.contains("to stderr"), "{stdout}");
    assert!(stderr.contains("to stderr 7\nno newline"), "{stderr}");
    let transcript = std::fs::read_to_string(directory.join("out.hdl.log")).unwrap();
    assert_eq!(transcript, "to stdout\nto stderr 7\nno newline");
}

/// One call site warns five times, the fifth saying the rest are suppressed,
/// however often the deck trips it.
#[test]
fn a_repeated_warning_is_shown_five_times_then_suppressed() {
    let directory = common::test_dir("warning_limit");
    let saves = ".save\n".repeat(9);
    std::fs::write(
        directory.join("saves.cir"),
        format!("* bare saves\nV1 in 0 1\nR1 in 0 1k\n{saves}.op\n.end\n"),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["run", "saves.cir"])
        .current_dir(&directory)
        .env_remove("RUST_LOG")
        .env_remove("RSPICE_OUTPUT_FORMAT")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        stderr
            .matches("save/print directive without output signals ignored")
            .count(),
        5,
        "{stderr}"
    );
    assert_eq!(
        stderr
            .matches(
                "save/print directive without output signals ignored (further occurrences of \
                 this warning will be suppressed)"
            )
            .count(),
        1,
        "{stderr}"
    );
}

/// The no-DC-path warning names a node nothing holds at DC and none a code
/// model accounts for. A `dac_bridge` output drives its node from ground, so
/// neither that node nor the RC load behind it floats; a digital net carries
/// no voltage at all. A capacitor midpoint still floats and is still warned.
#[test]
fn a_bridge_driven_node_and_a_digital_net_have_no_dc_path_warning() {
    let directory = common::test_dir("dc_path_bridge");
    std::fs::write(
        directory.join("bridge.cir"),
        "* dac_bridge into an RC load beside a floating capacitor midpoint\n\
         vc cntl 0 0.5\n\
         aosc cntl dosc osc1\n\
         .model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 \
         init_phase=0 rise_delay=1e-10 fall_delay=1e-10)\n\
         abr [dosc] [dd] dac1\n\
         .model dac1 dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=1n)\n\
         r1 dd out 1k\n\
         c1 out 0 1p\n\
         c2 cntl mid 1n\n\
         c3 mid 0 1n\n\
         .tran 1n 2u\n\
         .end\n",
    )
    .unwrap();
    let output = rspice_in(
        &directory,
        &["run", "bridge.cir", "-f", "csv", "-o", "out.csv"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warned: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("does not have a DC path to ground"))
        .collect();
    assert_eq!(warned.len(), 1, "{stderr}");
    assert!(
        warned[0].ends_with("Voltage Node (MID) does not have a DC path to ground"),
        "{stderr}"
    );
}

/// Every code model's single-ended voltage output drives its node from
/// ground, not only `dac_bridge`'s: neither a `slew` output nor an `astate`
/// output, nor the RC loads behind them, float. A capacitor midpoint still
/// floats and is still warned.
#[test]
fn a_node_any_code_model_voltage_output_drives_has_no_dc_path_warning() {
    let directory = common::test_dir("dc_path_voltage_output");
    std::fs::write(
        directory.join("outputs.cir"),
        "* slew and astate outputs into RC loads beside a floating capacitor midpoint\n\
         vin in 0 0.5\n\
         aslew in g slew1\n\
         .model slew1 slew(rise_slope=1e9 fall_slope=1e9)\n\
         r1 g gl 1k\n\
         c1 gl 0 1p\n\
         astate in s state1\n\
         .model state1 astate(astate_no=1)\n\
         r2 s sl 1k\n\
         c2 sl 0 1p\n\
         c3 in mid 1n\n\
         c4 mid 0 1n\n\
         .tran 1n 2u\n\
         .end\n",
    )
    .unwrap();
    let output = rspice_in(
        &directory,
        &["run", "outputs.cir", "-f", "csv", "-o", "out.csv"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let warned: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("does not have a DC path to ground"))
        .collect();
    assert_eq!(warned.len(), 1, "{stderr}");
    assert!(
        warned[0].ends_with("Voltage Node (MID) does not have a DC path to ground"),
        "{stderr}"
    );
}

#[test]
fn a_shared_hdl_byte_limit_retains_late_failure_counts_and_provenance() {
    let dir = common::test_dir("hdl_budget");
    std::fs::write(
        dir.join("parallel.cir"),
        include_str!("fixtures/cli_release/parallel.cir"),
    )
    .unwrap();
    std::fs::write(
        dir.join("trial.va"),
        include_str!("fixtures/cli_release/trial.va").replace(
            "$display(\"case=%0d\",bad);",
            "$display(\"case=%0d\",bad); if(bad) $error(\"mismatch\");",
        ),
    )
    .unwrap();
    for limit in ["0", "7"] {
        std::fs::write(dir.join("out.hdl.log"), "stale").unwrap();
        let out = rspice_in(
            &dir,
            &[
                "--error-format",
                "json",
                "run",
                "parallel.cir",
                "--jobs",
                "2",
                "--allow-failed-meas",
                "--hdl-output-bytes",
                limit,
                "-o",
                "out.csv",
                "-f",
                "csv",
                "--summary",
                "-",
                "--report-file",
                "checks.xml",
                "--report-format",
                "junit",
            ],
        );
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(summary["accepted"], false);
        assert_eq!(summary["counts"]["hdl_failures"], 2);
        assert_eq!(summary["counts"]["accepted_runs"], 1);
        let budget = &summary["hdl_output"];
        assert_eq!(
            budget["transcript"]["retained_bytes"],
            limit.parse::<u64>().unwrap()
        );
        assert!(budget["transcript"]["dropped_records"].as_u64().unwrap() >= 5);
        assert_eq!(budget["diagnostics"]["retained_bytes"], 0);
        assert_eq!(budget["diagnostics"]["dropped_records"], 2);
        assert_eq!(budget["diagnostics"]["errors"], 1);
        assert_eq!(budget["diagnostics"]["fatals"], 1);
        assert_eq!(summary["hdl_diagnostics"], serde_json::json!([]));
        let omitted = &summary["runs"][1]["omitted_hdl"];
        assert_eq!(omitted["records"], 2);
        assert_eq!(omitted["errors"], 1);
        assert_eq!(omitted["fatals"], 1);
        assert_eq!(omitted["first_failure"]["line"], 6);
        assert!(
            omitted["first_failure"]["file"]
                .as_str()
                .unwrap()
                .ends_with("trial.va")
        );
        let text = std::fs::read_to_string(dir.join("out.hdl.log")).unwrap();
        assert_eq!(
            text.matches("case=").count(),
            usize::from(limit == "7"),
            "{text}"
        );
        assert!(
            text.contains("HDL output truncated") && !text.contains("stale"),
            "{text}"
        );
        let xml = std::fs::read_to_string(dir.join("checks.xml")).unwrap();
        assert!(
            xml.contains("$error: 1, $fatal: 1") && xml.contains("trial.va:6"),
            "{xml}"
        );
        let diagnostics: Vec<serde_json::Value> = std::str::from_utf8(&out.stderr)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| d["diagnostic"]["code"] == "hdl_output_truncated")
                .count(),
            1
        );
        assert!(diagnostics.iter().any(|d| {
            d["diagnostic"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("trial failed")
        }));
    }
}
