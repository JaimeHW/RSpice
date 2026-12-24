//! End-to-end control execution through the ordinary public `run` command.

mod common;

use common::{passed, test_dir};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(deck: &Path, output: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "run"])
        .arg(deck)
        .arg("-o")
        .arg(output)
        .args(["-f", "csv", "--convergence", "robust"])
        .args(extra)
        .output()
        .expect("execute public CLI")
}

fn document(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).expect("published control data")).unwrap()
}

/// Each command writes to a name relative to the approved directory.
#[test]
fn control_redirection_requires_a_selected_output_directory() {
    let dir = test_dir("control-redirection");
    let deck = dir.join("redirect.cir");
    std::fs::write(
        &deck,
        "redirect\nV1 in 0 1\nR1 in 0 1k\n.control\necho hello > out.txt\n\
         echo more >> out.txt\n.endc\n.end\n",
    )
    .unwrap();
    let denied = run(&deck, &dir.join("blocked.csv"), &[]);
    assert!(!denied.status.success(), "{denied:?}");
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("--deck-output-dir"),
        "{denied:?}"
    );
    assert!(!dir.join("out.txt").exists());
    let exports = dir.join("exports");
    std::fs::create_dir(&exports).unwrap();
    let selected = ["--deck-output-dir", exports.to_str().unwrap()];
    passed(&run(&deck, &dir.join("result.csv"), &selected));
    assert!(!dir.join("out.txt").exists());
    let text = std::fs::read_to_string(exports.join("out.txt")).unwrap();
    assert_eq!(text, "hello\nmore\n");

    let escape = dir.join("escape.cir");
    std::fs::write(
        &escape,
        "escape\nV1 in 0 1\nR1 in 0 1k\n.control\necho hello > ../escaped.txt\n.endc\n.end\n",
    )
    .unwrap();
    let out = run(&escape, &dir.join("escape.csv"), &selected);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("outside the selected output directory"),
        "{stderr}"
    );
    assert!(!dir.join("escaped.txt").exists());

    let outside = std::path::absolute(dir.join("absolute-escape.txt")).unwrap();
    let absolute = dir.join("absolute.cir");
    std::fs::write(
        &absolute,
        format!(
            "absolute\nV1 in 0 1\nR1 in 0 1k\n.control\necho hello > {}\n.endc\n.end\n",
            outside.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    let out = run(&absolute, &dir.join("absolute.csv"), &selected);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("outside the selected output directory"),
        "{stderr}"
    );
    assert!(!outside.exists());
}

/// Explicit export permission still protects input files and caller outputs.
#[test]
fn control_write_publishes_a_raw_file_under_the_run_ownership_rules() {
    let dir = test_dir("control-write");
    let script =
        |line: &str| format!("write\nV1 in 0 1\nR1 in 0 1k\n.control\nop\n{line}\n.endc\n.end\n");

    let deck = dir.join("write.cir");
    std::fs::write(&deck, script("write out.raw v(in)")).unwrap();
    let denied = run(&deck, &dir.join("blocked.csv"), &[]);
    assert!(!denied.status.success(), "{denied:?}");
    assert!(!dir.join("out.raw").exists());
    assert!(!dir.join("blocked.op-001.csv").exists());
    let selected = ["--deck-output-dir", dir.to_str().unwrap()];
    passed(&run(&deck, &dir.join("result.csv"), &selected));
    let raw = std::fs::read(dir.join("out.raw")).unwrap();
    assert!(raw.starts_with(b"Title: write\n"));
    assert!(raw.windows(8).any(|window| window == b"Binary:\n"));

    let claimed = dir.join("claimed.cir");
    std::fs::write(&claimed, script("write claimed.csv")).unwrap();
    let out = run(&claimed, &dir.join("claimed.csv"), &selected);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("collides with"), "{stderr}");

    let tagged = dir.join("tagged.cir");
    std::fs::write(&tagged, script("write tagged.op-001.csv")).unwrap();
    let out = run(&tagged, &dir.join("tagged.csv"), &selected);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("collides with"), "{stderr}");

    let source = dir.join("source.cir");
    std::fs::write(&source, script("write source.cir")).unwrap();
    let authored = std::fs::read(&source).unwrap();
    let out = run(
        &source,
        &dir.join("source.csv"),
        &[
            "--deck-output-dir",
            dir.to_str().unwrap(),
            "--replace-deck-files",
        ],
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("would overwrite source"), "{stderr}");
    assert_eq!(std::fs::read(&source).unwrap(), authored);

    let escape = dir.join("escape.cir");
    std::fs::write(&escape, script("write ../escaped.raw")).unwrap();
    let out = run(&escape, &dir.join("escape.csv"), &selected);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("outside the selected output directory"),
        "{stderr}"
    );
    assert!(!dir.parent().unwrap().join("escaped.raw").exists());
}

#[test]
fn appendwrite_requires_replacement_and_overwrite_discards_the_prefix() {
    let dir = test_dir("control-append");
    let deck = dir.join("append.cir");
    let output = dir.join("existing.txt");
    let selected = ["--deck-output-dir", dir.to_str().unwrap()];
    let replace = [
        "--deck-output-dir",
        dir.to_str().unwrap(),
        "--replace-deck-files",
    ];
    let script = |commands: &str| {
        format!("append\nV1 in 0 1\nR1 in 0 1k\n.control\n{commands}\n.endc\n.end\n")
    };
    std::fs::write(&output, b"prefix\n").unwrap();
    std::fs::write(
        &deck,
        script("echo first > new.txt\necho second >> existing.txt"),
    )
    .unwrap();
    for opts in [&[][..], &selected[..]] {
        let denied = run(&deck, &dir.join("blocked.csv"), opts);
        assert!(!denied.status.success(), "{denied:?}");
        assert_eq!(std::fs::read(&output).unwrap(), b"prefix\n");
        assert!(!dir.join("new.txt").exists());
    }
    passed(&run(&deck, &dir.join("ok.csv"), &replace));
    assert_eq!(std::fs::read(&output).unwrap(), b"prefix\nsecond\n");
    std::fs::write(
        &deck,
        script("echo old >> existing.txt\necho fresh > existing.txt\necho last >> existing.txt"),
    )
    .unwrap();
    passed(&run(&deck, &dir.join("ok.csv"), &replace));
    assert_eq!(std::fs::read(&output).unwrap(), b"fresh\nlast\n");
}

#[test]
fn a_failed_control_check_cannot_publish_deck_named_files() {
    let dir = test_dir("control-rejection");
    let deck = dir.join("rejected.cir");
    let output = dir.join("existing.txt");
    std::fs::write(&output, b"untouched").unwrap();
    std::fs::write(
        &deck,
        "rejection\nV1 in 0 1\nR1 in 0 1k\n.control\nop\necho first > new.txt\n\
         echo more >> existing.txt\nquit 1\n.endc\n.end\n",
    )
    .unwrap();
    let rejected = run(
        &deck,
        &dir.join("requested.csv"),
        &[
            "--deck-output-dir",
            dir.to_str().unwrap(),
            "--replace-deck-files",
        ],
    );
    assert_eq!(rejected.status.code(), Some(3), "{rejected:?}");
    assert!(dir.join("requested.op-001.csv").is_file());
    assert_eq!(std::fs::read(output).unwrap(), b"untouched");
    assert!(!dir.join("new.txt").exists());
}

#[test]
fn redirected_print_and_wrdata_share_control_export_policy() {
    let dir = test_dir("control-print");
    for command in ["print v(in) > print.txt", "wrdata print.txt v(in)"] {
        let deck = dir.join("print.cir");
        std::fs::write(
            &deck,
            format!(
                "print\nV1 in 0 1\nR1 in 0 1k\n.control\ndc V1 0 2 1\n{command}\n.endc\n.end\n"
            ),
        )
        .unwrap();
        let denied = run(&deck, &dir.join("blocked.csv"), &[]);
        assert!(!denied.status.success(), "{denied:?}");
        assert!(!dir.join("print.txt").exists());
        assert!(!dir.join("blocked.dc-001.csv").exists());
        passed(&run(
            &deck,
            &dir.join("ok.csv"),
            &["--deck-output-dir", dir.to_str().unwrap()],
        ));
        assert!(!std::fs::read(dir.join("print.txt")).unwrap().is_empty());
        std::fs::remove_file(dir.join("print.txt")).unwrap();
    }
}

/// A block the script never closes invalidates the entire request, even if
/// an earlier command could produce an apparently successful result.
#[test]
fn control_unclosed_block_fails_before_the_first_command() {
    let dir = test_dir("control-unclosed");
    let deck = dir.join("unclosed.cir");
    std::fs::write(
        &deck,
        "unclosed\nV1 1 0 1\nR1 1 0 1\n.control\necho before\nop\nif 1\necho inside\n\
         .endc\n.end\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("run")
        .arg(&deck)
        .arg("-o")
        .arg(dir.join("result.csv"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    assert!(!dir.join("result.csv").exists());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("before\n"), "{stdout}");
    assert!(!stdout.contains("inside"), "{stdout}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unclosed.cir:7") && stderr.contains("unclosed `if`"),
        "{stderr}"
    );
}

/// ngspice plots a complex vector's real part on a rectangular grid
/// (frontend/plotting/graf.c:1048), so an AC `plot v(out)` draws
/// 1 / (1 + (wRC)^2) for an RC low-pass rather than stopping the script.
#[test]
fn control_plot_draws_a_complex_vector_as_its_real_part() {
    let dir = test_dir("control-complex-plot");
    let deck = dir.join("complex.cir");
    std::fs::write(
        &deck,
        "complex plot\nV1 in 0 dc 0 ac 1\nR1 in out 1k\nC1 out 0 1u\n.control\n\
         ac lin 3 100 300\nplot v(out)\n.endc\n.end\n",
    )
    .unwrap();
    passed(&run(&deck, &dir.join("result.csv"), &[]));
    let svg = std::fs::read_to_string(dir.join("result.control-001.svg")).unwrap();
    for frequency in [100.0, 300.0] {
        let wrc = 2.0 * std::f64::consts::PI * frequency * 1e-3;
        let real = 1.0 / (1.0 + wrc * wrc);
        assert!(svg.contains(&format!(">{real:.3e}<")), "{real:.3e}: {svg}");
    }
}

/// A plot's files are bounded by the values the run may store, not by the
/// budget for the data files a deck reads: a plot far past that budget is
/// published whole, and one past what the value cap allows is refused whole.
#[test]
fn a_plot_is_bounded_by_the_result_value_cap() {
    let dir = test_dir("control-plot-budget");
    let deck = dir.join("plot.cir");
    let traces = "v(out) ".repeat(60);
    std::fs::write(
        &deck,
        format!(
            "plot budget\nV1 in 0 dc 0 ac 1\nR1 in out 1k\nC1 out 0 1u\n.control\n\
             ac lin 3 100 300\nplot {traces}\n.endc\n.end\n"
        ),
    )
    .unwrap();
    let run_with = |stem: &str, setting: &str| {
        let config = dir.join(format!("{stem}.toml"));
        std::fs::write(&config, format!("[resources]\n{setting}\n")).unwrap();
        Command::new(env!("CARGO_BIN_EXE_rspice"))
            .arg("--config")
            .arg(config)
            .args(["--quiet", "--error-format", "json", "run"])
            .arg(&deck)
            .arg("-o")
            .arg(dir.join(format!("{stem}.csv")))
            .args(["-f", "csv"])
            .output()
            .expect("execute public CLI")
    };

    passed(&run_with("kept", "max_external_data_bytes=64"));
    let kept = document(&dir.join("kept.control-001.json"));
    assert_eq!(kept["traces"].as_array().unwrap().len(), 60);
    assert!(dir.join("kept.control-001.svg").is_file());

    let refused = run_with("refused", "max_result_values=32");
    assert_eq!(refused.status.code(), Some(75), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("result_values"), "{stderr}");
    assert!(!dir.join("refused.control-001.json").exists());
}

#[test]
fn control_cd_cannot_redirect_exports_to_an_absolute_input_directory() {
    let dir = test_dir("control-inputdir");
    let deck = dir.join("inputdir.cir");
    std::fs::write(
        &deck,
        "inputdir\nV1 in 0 1\nR1 in 0 1k\n.control\ncd $inputdir\necho there > beside.txt\n\
         .endc\n.end\n",
    )
    .unwrap();
    let exports = dir.join("exports");
    std::fs::create_dir(&exports).unwrap();
    let result = run(
        &std::path::absolute(&deck).unwrap(),
        &dir.join("result.csv"),
        &["--deck-output-dir", exports.to_str().unwrap()],
    );
    assert!(!result.status.success(), "{result:?}");
    assert!(!dir.join("beside.txt").exists());
}

#[test]
fn complex_control_scalars_reach_print_publication_without_projection() {
    let dir = test_dir("control-complex-scalars");
    let deck = dir.join("complex.cir");
    std::fs::write(
        &deck,
        "complex control\nV1 in 0 1\nR1 in 0 1k\n.control\n\
         let z = 2-3j\nif 1e-300j\nop\nend\nprint z 2*$z\n.endc\n.end\n",
    )
    .unwrap();
    passed(&run(&deck, &dir.join("result.csv"), &[]));
    assert!(dir.join("result.op-001.csv").is_file());
    let print = document(&dir.join("result.control-001.json"));
    assert_eq!(print["traces"].as_array().unwrap().len(), 2);
    assert_eq!(
        print["traces"][0]["y"]["samples"],
        serde_json::json!([[2.0, -3.0]])
    );
    assert_eq!(
        print["traces"][1]["y"]["samples"],
        serde_json::json!([[4.0, -6.0]])
    );
}

#[test]
fn complex_control_options_fail_before_result_publication() {
    let dir = test_dir("control-complex-refusal");
    for (index, command) in ["set num_threads=z", "option reltol=0.02 abstol={z}"]
        .iter()
        .enumerate()
    {
        let deck = dir.join(format!("invalid-{index}.cir"));
        std::fs::write(
            &deck,
            format!("complex control\nV1 in 0 1\nR1 in 0 1k\n.control\nlet z = 2+1e-300j\n{command}\nop\n.endc\n.end\n"),
        ).unwrap();
        let result = run(&deck, &dir.join(format!("result-{index}.csv")), &[]);
        assert!(!result.status.success());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains("real value"), "{error}");
        assert!(!dir.join(format!("result-{index}.op-001.csv")).exists());
    }
}

#[test]
fn invalid_analysis_numeric_fields_fail_before_direct_or_control_publication() {
    let dir = test_dir("analysis-complex-fields");
    for (index, command) in [
        "ac lin 3 1 {2+1j}",
        "tran 1u 1m {1u+1j}",
        "dc V1 0 {2+1j} .1",
        "ac lin 3.5 1 10",
        "ac lin 1e100 1 10",
        "ac lin 0 1 10",
    ]
    .iter()
    .enumerate()
    {
        for control in [false, true] {
            let stem = format!("invalid-{index}-{control}");
            let deck = dir.join(format!("{stem}.cir"));
            let cards = if control {
                format!(".control\n{command}\n.endc")
            } else {
                format!(".{command}")
            };
            std::fs::write(
                &deck,
                format!("numeric fields\nV1 in 0 1 AC 1\nR1 in 0 1k\n{cards}\n.end\n"),
            )
            .unwrap();
            let result = run(&deck, &dir.join(format!("{stem}.csv")), &[]);
            assert!(!result.status.success(), "{cards}");
            let error = String::from_utf8_lossy(&result.stderr);
            let expected = if index < 3 { "real value" } else { "integer" };
            assert!(error.contains(expected), "{cards}: {error}");
            assert!(!dir.join(format!("{stem}.csv")).exists());
            for family in ["ac", "tran", "dc"] {
                assert!(!dir.join(format!("{stem}.{family}-001.csv")).exists());
            }
        }
    }
    let valid = dir.join("projected.cir");
    std::fs::write(&valid, "projected frequency\nV1 in 0 1 AC 1\nR1 in 0 1k\n.control\nac lin 3 1 {real(2+1j)}\n.endc\n.end\n").unwrap();
    passed(&run(&valid, &dir.join("projected.csv"), &[]));
    let csv = std::fs::read_to_string(dir.join("projected.ac-001.csv")).unwrap();
    let frequencies = common::delimited_data_text(&csv, b',')
        .lines()
        .skip(1)
        .map(|line| line.split(',').next().unwrap().parse::<f64>().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(frequencies, [1.0, 1.5, 2.0]);
}

#[test]
fn linear_unit_step_sweeps_publish_every_frequency_through_all_routes() {
    let dir = test_dir("ac-unit-step");
    for (route, cards) in [
        ("direct", ".ac lin 3 1 3"),
        ("explicit", ".control\nac lin 3 1 3\n.endc"),
        ("run", ".ac lin 3 1 3\n.control\nrun\n.endc"),
    ] {
        let deck = dir.join(format!("{route}.cir"));
        let output = dir.join(format!("{route}.csv"));
        std::fs::write(
            &deck,
            format!("unit step\nV1 in 0 1 AC 1\nR1 in 0 1k\n{cards}\n.end\n"),
        )
        .unwrap();
        passed(&run(&deck, &output, &[]));
        let published = if route == "direct" {
            output
        } else {
            dir.join(format!("{route}.ac-001.csv"))
        };
        let csv = std::fs::read_to_string(published).unwrap();
        let frequencies = common::delimited_data_text(&csv, b',')
            .lines()
            .skip(1)
            .map(|line| line.split(',').next().unwrap().parse::<f64>().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(frequencies, [1.0, 2.0, 3.0], "{route}");
    }
}

#[test]
fn event_flux_tolerance_cli_and_control_settings_validate_before_publication() {
    let dir = test_dir("control-event-flux");
    let deck = dir.join("flux.cir");
    std::fs::write(
        &deck,
        "event flux setting\nV1 n 0 1\nR1 n 0 1k\n.options eventfluxtol=2e-24\n.control\noption eventfluxtol=4e-24\nop\n.endc\n.end\n",
    ).unwrap();
    passed(&run(
        &deck,
        &dir.join("valid.csv"),
        &["--event-flux-abstol", "3e-24"],
    ));
    assert!(dir.join("valid.op-001.csv").is_file());
    let invalid = run(
        &deck,
        &dir.join("invalid.csv"),
        &["--event-flux-abstol", "0"],
    );
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("--event-flux-abstol"));
    assert!(!dir.join("invalid.op-001.csv").exists());
}

#[test]
fn original_bjt_control_loop_publishes_six_datasets_and_its_plot() {
    let dir = test_dir("control-bjt");
    let deck = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/paranoia/control_structs/foreach_bjt_ft.sp");
    passed(&run(
        &deck,
        &dir.join("result.csv"),
        &[
            "--reltol",
            "1e-10",
            "--abstol",
            "1e-18",
            "--voltage-abstol",
            "1e-12",
            "--gmin",
            "0",
        ],
    ));
    for ordinal in 1..=6 {
        let data =
            std::fs::read_to_string(dir.join(format!("result.ac-{ordinal:03}.csv"))).unwrap();
        assert!(data.starts_with("frequency,"));
        assert_eq!(common::delimited_data_text(&data, b',').lines().count(), 58);
    }
    let plot = document(&dir.join("result.control-001.json"));
    assert_eq!(plot["schema"], "rspice.control-presentation");
    assert_eq!(plot["version"], 3);
    assert_eq!(plot["traces"].as_array().unwrap().len(), 6);
    assert_eq!(plot["x_logarithmic"], true);
    assert_eq!(plot["y_limits"], serde_json::json!([0.1, 100.0]));
    for (index, trace) in plot["traces"].as_array().unwrap().iter().enumerate() {
        assert_eq!(trace["y"]["dataset"], format!("ac{}", index + 1));
        assert_eq!(trace["y"]["samples"].as_array().unwrap().len(), 57);
        assert_eq!(trace["y"]["unit"], "A");
    }
    let svg = std::fs::read_to_string(dir.join("result.control-001.svg")).unwrap();
    assert!(
        svg.contains("<svg")
            && svg.contains("ac1.vgain#branch")
            && svg.contains("ac6.vgain#branch")
    );
}

#[test]
fn original_memristor_control_script_publishes_each_time_grid_and_xy_plot() {
    let dir = test_dir("control-memristor");
    let deck = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/paranoia/memristor/memristor.sp");
    passed(&run(&deck, &dir.join("result.csv"), &[]));
    for ordinal in 1..=3 {
        assert!(dir.join(format!("result.tran-{ordinal:03}.csv")).is_file());
    }
    for ordinal in [1, 3, 4, 5] {
        assert!(
            dir.join(format!("result.control-{ordinal:03}.svg"))
                .is_file()
        );
    }
    let resistance = document(&dir.join("result.control-003.json"));
    let current = document(&dir.join("result.control-005.json"));
    // The traces stop at stime/1.4, stime and stime/1.1 as `$&` gives them,
    // to the six digits of ngspice's `%G`.
    for (index, stop) in [7.14286e-9, 1e-8, 9.09091e-9].iter().enumerate() {
        let trace = &resistance["traces"][index];
        assert_eq!(trace["y"]["unit"], "ohm");
        let last = trace["x"]["samples"].as_array().unwrap().last().unwrap()[0]
            .as_f64()
            .unwrap();
        assert!((last / stop - 1.0).abs() < 1e-12);
        let trace = &current["traces"][index];
        assert_eq!(trace["x"]["dataset"], trace["y"]["dataset"]);
        assert_eq!(trace["x"]["unit"], "V");
        assert_eq!(trace["x"]["voltage_sources"].as_array().unwrap().len(), 1);
        assert_eq!(trace["x"]["voltage_sources"][0]["node_name"], "1");
        assert_eq!(
            trace["x"]["voltage_sources"][0]["dataset"],
            trace["x"]["dataset"]
        );
        assert!(trace["x"]["voltage_sources"][0].get("impulses").is_some());
        assert_eq!(
            trace["y"]["current_sources"][0]["owner"]["branchName"],
            "v1"
        );
        assert!(trace["y"]["current_sources"][0].get("impulses").is_some());
    }
}

#[test]
fn original_ring_control_options_execute_the_full_five_nanoseconds() {
    let dir = test_dir("control-ring-options");
    let deck =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/paranoia/various/ro_17_4.cir");
    passed(&run(&deck, &dir.join("ring.csv"), &[]));
    let plot = document(&dir.join("ring.control-001.json"));
    let traces = plot["traces"].as_array().unwrap();
    assert_eq!(traces.len(), 2);
    let time = traces[0]["x"]["samples"].as_array().unwrap();
    assert_eq!(time.last().unwrap()[0].as_f64().unwrap(), 5e-9);
    let voltage = traces[0]["y"]["samples"].as_array().unwrap();
    let initial = voltage[0][0].as_f64().unwrap();
    // NOINIT suppresses a listing; it must not turn off the DC startup solve.
    assert!(initial > 0.9 && initial < 1.1);
    assert_eq!(plot["y_limits"], serde_json::json!([-1.0, 6.0]));
    assert_eq!(
        traces[1]["y"]["current_sources"][0]["owner"]["branchName"],
        "vdd"
    );
    assert!(dir.join("ring.tran-001.csv").is_file());
    // Startup phase/period accuracy remains a separate, unchanged corpus gate.
}

#[test]
fn included_control_commands_keep_source_locations_and_publish_atomically() {
    let dir = test_dir("control-include");
    let search = dir.join("models");
    std::fs::create_dir(&search).unwrap();
    let deck = dir.join("root.sp");
    let child = search.join("commands.inc");
    std::fs::write(
        &deck,
        "included control\nV1 out 0 0\nR1 out 0 1k\n.include commands.inc\n.end\n",
    )
    .unwrap();
    let script =
        ".control\nforeach bias 1 2\nalter v1 $bias\nop\nend\nprint op1.v(out) op2.v(out)\n.endc\n";
    std::fs::write(&child, script).unwrap();
    let success = run(
        &deck,
        &dir.join("first.csv"),
        &["-I", search.to_str().unwrap()],
    );
    passed(&success);
    let stdout = String::from_utf8(success.stdout).unwrap();
    assert!(stdout.contains("1.00000000000000000e0") && stdout.contains("2.00000000000000000e0"));
    assert!(dir.join("first.op-001.csv").is_file() && dir.join("first.op-002.csv").is_file());

    std::fs::write(
        &child,
        script.replace("print op1.v(out) op2.v(out)", "print v(missing)"),
    )
    .unwrap();
    let existing = dir.join("failed.op-001.csv");
    std::fs::write(&existing, "previous result\n").unwrap();
    let failed = run(
        &deck,
        &dir.join("failed.csv"),
        &["-I", search.to_str().unwrap()],
    );
    assert!(!failed.status.success());
    let diagnostic = String::from_utf8_lossy(&failed.stderr);
    assert!(diagnostic.contains("commands.inc:6"), "{diagnostic}");
    assert_eq!(
        std::fs::read_to_string(existing).unwrap(),
        "previous result\n"
    );
    assert!(!dir.join("failed.op-002.csv").exists());
}

#[test]
fn quit_status_and_batch_commands_run_as_ngspice_b_runs_them() {
    let dir = test_dir("control-batch-quit");
    let body = "batch quit\nV1 in 0 dc 2\nR1 in out 1k\nR2 out 0 3k\n.control\n\
                set noaskquit xbrushwidth=2 color0=white\nop\necho first \"two  words\"\n\
                plot v(missing) ylabel 'x'\ngnuplot g v(out)\nlisting\nrusage\ndisplay\n";
    let deck = |name: &str, quit: &str| {
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!("{body}{quit}\necho after-quit\n.endc\n.end\n"),
        )
        .unwrap();
        path
    };
    let failing = deck("fail.cir", "quit 1");
    let summary = dir.join("fail.json");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .arg("run")
        .arg(&failing)
        .arg("-o")
        .arg(dir.join("fail.csv"))
        .arg("--summary")
        .arg(&summary)
        .output()
        .unwrap();
    // A nonzero `quit` is the deck's own failed check: exit 3, status kept.
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("first two  words\n"), "{stdout}");
    assert!(!stdout.contains("\nafter-quit\n"), "{stdout}");
    assert!(
        stdout.contains("\tbatch quit\n\n     1 : batch quit\n"),
        "{stdout}"
    );
    assert!(stdout.contains("    14 : quit 1\n"), "{stdout}");
    assert!(
        stdout.contains("Total elapsed time (seconds) = "),
        "{stdout}"
    );
    assert!(
        stdout.contains("    v1#branch           : current, real, 1 long\n"),
        "{stdout}"
    );
    assert!(stderr.contains("Warning: plot not drawn"), "{stderr}");
    assert!(
        stderr.contains("Warning: command 'gnuplot' is not available"),
        "{stderr}"
    );
    assert!(stderr.contains("quit with status 1"), "{stderr}");
    let report = std::fs::read_to_string(&summary).unwrap();
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!(
        report["runs"][0]["error_details"]["exit_status"], 1,
        "{report}"
    );
    assert!(dir.join("fail.op-001.csv").is_file());
    // com_quit reads the status with %d: `noask` and `0` both exit normally.
    for (name, quit) in [("noask.cir", "quit noask"), ("zero.cir", "quit 0")] {
        passed(&run(
            &deck(name, quit),
            &dir.join(format!("{name}.csv")),
            &[],
        ));
    }
}
