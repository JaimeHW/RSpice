//! Checkpoint/resume segmentation and two-port S-parameter extraction.

mod common;

use common::{run_rspice, test_dir};

use std::process::Command;

#[test]
fn unusable_explicit_checkpoint_is_refused_before_write_and_preserves_destination() {
    let dir = test_dir("checkpoint_preflight_preserves_destination");
    // The event network is portable, but the external source's stimulus
    // file is not part of a checkpoint.
    let events = dir.join("events.txt");
    std::fs::write(&events, "0 0s\n1n 1s\n").expect("write d_source events");
    let deck = dir.join("stateful.cir");
    std::fs::write(
        &deck,
        format!(
            "checkpoint preflight blocker\n\
             a_src [d] src\n\
             a_dac [d] [out] dac\n\
             .model src d_source (input_file=\"{}\")\n\
             .model dac dac_bridge (out_low=0 out_high=5 out_undef=2.5 t_rise=1p t_fall=1p)\n\
             rload out 0 1k\n\
             .TRAN 100p 2n\n\
             .END\n",
            events.to_string_lossy().replace('\\', "/")
        ),
    )
    .expect("write blocked checkpoint deck");
    let checkpoint = dir.join("state.chk");
    let original = b"last known good checkpoint bytes";
    std::fs::write(&checkpoint, original).expect("seed existing checkpoint");

    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--checkpoint",
        checkpoint.to_str().unwrap(),
    ]);

    // `ExitCode::Capability` (69): the deck is well formed and this build
    // declines to checkpoint it, which is a different outcome from a run that
    // failed, and automation sorts the two differently.
    assert_eq!(
        output.status.code(),
        Some(69),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("checkpoint capability preflight failed")
            && stderr.contains("external d_source stimulus rows"),
        "CLI must surface core checkpoint capability failure: {stderr}"
    );
    assert_eq!(
        std::fs::read(&checkpoint).expect("read preserved checkpoint"),
        original,
        "preflight refusal must preserve the previous destination byte-for-byte"
    );
    assert!(
        std::fs::read_dir(&dir).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".rspice-checkpoint.tmp.")),
        "preflight refusal must not create an atomic-write temporary"
    );
    std::fs::remove_dir_all(dir).expect("remove checkpoint preflight fixture");
}

#[test]
fn xspice_checkpoint_keeps_a_cancelled_glitch_and_a_pending_edge_across_processes() {
    // The first pulse is shorter than the gate's delay. At 2 ns that pulse
    // has been cancelled and the later rising edge has yet to reach the DAC.
    let dir = test_dir("xspice_pending_edge");
    let run = |name: &str, restart: &str| {
        let deck = dir.join(format!("{name}.cir"));
        let csv = dir.join(format!("{name}.csv"));
        std::fs::write(
            &deck,
            format!(
                "* inertial buffer into a DAC
vin in 0 pwl(0 0 0.4n 0 0.41n 1 0.7n 1 0.71n 0 1n 0 1.01n 1)
aadc [in] [d] adc
abuf [d] [q] gate
adac [q] [out] dac
.model adc adc_bridge(in_low=0.5 in_high=0.5 rise_delay=10p fall_delay=10p)
.model gate d_buffer(rise_delay=2n fall_delay=2n inertial_delay=true)
.model dac dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=1n)
rload out 0 1k
.tran 50p 6n
.options restart {restart}
.end
"
            ),
        )
        .unwrap();
        let result = run_rspice(&[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            csv.to_str().unwrap(),
            "-f",
            "csv",
        ]);
        assert!(
            result.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        csv
    };
    let whole = run("whole", "job=state initial_interval=2n");
    let suffix = run("suffix", "file=state2e-09");
    assert!((last_vout(&whole).1 - 1.0).abs() < 1e-9);
    let rows = |path: &std::path::Path| {
        common::delimited_data_text(&std::fs::read_to_string(path).unwrap(), b',')
            .lines()
            .skip(1)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let resumed = rows(&suffix);
    assert!(resumed.len() > 2 && csv_times(&suffix)[0] < 2.1e-9);
    assert!(rows(&whole).ends_with(&resumed));
    std::fs::remove_dir_all(dir).unwrap();
}

fn last_vout(path: &std::path::Path) -> (f64, f64) {
    let text = std::fs::read_to_string(path).expect("read csv");
    let text = common::delimited_data_text(&text, b',');
    let header: Vec<&str> = text.lines().next().expect("header").split(',').collect();
    let vout_col = header
        .iter()
        .position(|c| c.eq_ignore_ascii_case("V(OUT)"))
        .expect("V(OUT) column");
    let last = text.lines().last().expect("data");
    let fields: Vec<&str> = last.split(',').collect();
    (
        fields[0].parse().expect("time"),
        fields[vout_col].parse().expect("vout"),
    )
}

fn csv_times(path: &std::path::Path) -> Vec<f64> {
    common::delimited_data_text(&std::fs::read_to_string(path).expect("read csv"), b',')
        .lines()
        .skip(1)
        .map(|line| {
            line.split(',')
                .next()
                .expect("time column")
                .parse()
                .expect("numeric time")
        })
        .collect()
}

fn assert_retained_gaps_at_most(path: &std::path::Path, maximum_interval: f64) {
    let times = csv_times(path);
    assert!(
        times.len() >= 2,
        "{} must contain a time series",
        path.display()
    );
    for window in times.windows(2) {
        let gap = window[1] - window[0];
        let scale = window[0]
            .abs()
            .max(window[1].abs())
            .max(maximum_interval.abs())
            .max(f64::MIN_POSITIVE);
        let tolerance = 64.0 * f64::EPSILON * scale;
        assert!(
            gap <= maximum_interval + tolerance,
            "{} retained gap {gap:.17e}s from {:.17e}s to {:.17e}s exceeds {maximum_interval:.17e}s (64-ULP-scale tolerance {tolerance:.17e}s)",
            path.display(),
            window[0],
            window[1]
        );
    }
}

const BUG_1284_FIRST: &str =
    include_str!("../../../tests/xyce/Netlists/Certification_Tests/BUG_1284/bug_1284_first.cir");
const BUG_1284_RESTARTED: &str = include_str!(
    "../../../tests/xyce/Netlists/Certification_Tests/BUG_1284/bug_1284_restarted.cir"
);

#[test]
fn xyce_bug_1284_job_writes_20ns_checkpoint_and_file_resumes_to_50ns() {
    let dir = test_dir("bug1284_restart");
    let first = dir.join("bug_1284_first.cir");
    let restarted = dir.join("bug_1284_restarted.cir");
    std::fs::write(&first, BUG_1284_FIRST).expect("write first-stage BUG_1284 deck");
    std::fs::write(&restarted, BUG_1284_RESTARTED).expect("write restart BUG_1284 deck");

    let output = run_rspice(&["--quiet", "run", first.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "BUG_1284 checkpoint writer failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for name in [
        "trans_test0",
        "trans_test5e-09",
        "trans_test1e-08",
        "trans_test1.5e-08",
        "trans_test2e-08",
    ] {
        assert!(
            dir.join(name).is_file(),
            "missing restart checkpoint {name}"
        );
    }
    assert!(
        std::fs::read(dir.join("trans_test2e-08"))
            .expect("read default-encoded authored checkpoint")
            .starts_with(b"RSPICE-CPACK\0\0\0\0"),
        "authored RESTART JOB must default to packed persistence"
    );

    let resumed_csv = dir.join("resumed.csv");
    let output = run_rspice(&[
        "--quiet",
        "run",
        restarted.to_str().unwrap(),
        "-o",
        resumed_csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "BUG_1284 checkpoint reader failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let resumed_text =
        std::fs::read_to_string(&resumed_csv).expect("read resumed transient output");
    let final_time = common::delimited_data_text(&resumed_text, b',')
        .lines()
        .last()
        .expect("resumed transient has samples")
        .split(',')
        .next()
        .expect("resumed transient has a time column")
        .parse::<f64>()
        .expect("resumed final time is numeric");
    assert!(
        (final_time - 50e-9).abs() <= 1e-18,
        "restart must reach the authored extended stop time, got {final_time:.17e}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// An `.OPTIONS RESTART FILE` run that writes the output its JOB run wrote appends to the JOB
/// run's store from the checkpoint on: resumed from a checkpoint inside the run, it takes the
/// JOB run's steps, so its rawfile, its measures and its store are the JOB run's.
#[test]
fn a_restart_file_run_into_the_job_runs_output_appends_to_its_store() {
    let dir = test_dir("restart_store_append");
    let line = "* lossless line\nVIN 1 0 PULSE(0 5 0 0.1N 0.1N 5N 25N)\nRIN 1 2 50\n\
                TLINE 2 0 3 0 Z0=50 TD=10N\nRL 3 0 50\n.TRAN 0.25N 20N\n\
                .meas tran v3max MAX V(3)\n.meas tran v2avg AVG V(2)\n";
    let (job, file) = (dir.join("job.cir"), dir.join("file.cir"));
    std::fs::write(
        &job,
        format!("{line}.options restart job=state initial_interval=5n\n.end\n"),
    )
    .unwrap();
    std::fs::write(
        &file,
        format!("{line}.options restart file=state1e-08\n.end\n"),
    )
    .unwrap();
    let summary = dir.join("summary.json");
    let run = |deck: &std::path::Path, output: &std::path::Path| {
        let result = run_rspice(&[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            output.to_str().unwrap(),
            "--summary",
            summary.to_str().unwrap(),
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        common::read_json(&summary)
    };
    let (whole, out) = (dir.join("whole.raw"), dir.join("out.raw"));
    let job_run = run(&job, &whole);
    run(&job, &out);
    let restarted = run(&file, &out);
    assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&whole).unwrap());
    assert_eq!(
        restarted["runs"][0]["measurements"],
        job_run["runs"][0]["measurements"]
    );
    for field in ["rows", "digest"] {
        assert_eq!(restarted["stores"][0][field], job_run["stores"][0][field]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--compress` decimates only the published waveform. An authored
/// `.OPTIONS RESTART` writes its checkpoints from the accepted trajectory, so
/// the two compose: every restart file stays byte-identical and only the
/// exported table shrinks.
#[test]
fn compression_composes_with_an_authored_restart_schedule() {
    let plain = test_dir("restart_compress_plain");
    let compressed = test_dir("restart_compress_compressed");
    let checkpoints = [
        "trans_test0",
        "trans_test5e-09",
        "trans_test1e-08",
        "trans_test1.5e-08",
        "trans_test2e-08",
    ];

    let mut exported = Vec::new();
    for (dir, extra) in [
        (&plain, Vec::new()),
        (&compressed, vec!["--compress", "--compress-tol", "1e-6"]),
    ] {
        let deck = dir.join("bug_1284_first.cir");
        std::fs::write(&deck, BUG_1284_FIRST).expect("write restart deck");
        let table = dir.join("first.csv");
        let mut args = vec![
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            table.to_str().unwrap(),
            "-f",
            "csv",
        ];
        args.extend(extra);
        let output = run_rspice(&args);
        assert!(
            output.status.success(),
            "restart run failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        exported.push(std::fs::read_to_string(&table).expect("read restart export"));
    }

    for name in checkpoints {
        let left = std::fs::read(plain.join(name)).expect("read uncompressed restart checkpoint");
        let right =
            std::fs::read(compressed.join(name)).expect("read compressed restart checkpoint");
        assert_eq!(
            left, right,
            "compression changed the authored restart checkpoint {name}"
        );
    }

    let rows = |text: &str| text.lines().count();
    assert!(
        rows(&exported[1]) < rows(&exported[0]),
        "the compressed restart run retained every row, so this test proves nothing"
    );

    let _ = std::fs::remove_dir_all(&plain);
    let _ = std::fs::remove_dir_all(&compressed);
}

#[test]
fn unicode_restart_names_round_trip_through_job_and_file() {
    // Each stem occupies four UTF-8 bytes, with byte three inside a character.
    // Check both authored JOB names and FILE names with a dotted extension.
    for name in ["éé", "🦀", "x電"] {
        let dir = test_dir("unicode_restart");
        let deck = dir.join("circuit.cir");
        let circuit =
            "* Unicode checkpoint namespace\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\nC1 out 0 1p\n";
        std::fs::write(
            &deck,
            format!(
                "{circuit}.TRAN 50p 2n\n.OPTIONS RESTART JOB={name} INITIAL_INTERVAL=2n\n.END\n"
            ),
        )
        .unwrap();
        let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
        assert!(
            output.status.success(),
            "JOB={name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let checkpoint = dir.join(format!("{name}2e-09"));
        let saved = std::fs::read(&checkpoint).expect("authored Unicode checkpoint");
        let file_name = format!("{name}.chk");
        let input = dir.join(&file_name);
        std::fs::copy(&checkpoint, &input).unwrap();
        std::fs::write(
            &deck,
            format!("{circuit}.TRAN 50p 4n\n.OPTIONS RESTART FILE={file_name}\n.END\n"),
        )
        .unwrap();
        let csv = dir.join("resumed.csv");
        let output = run_rspice(&[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            csv.to_str().unwrap(),
            "-f",
            "csv",
        ]);
        assert!(
            output.status.success(),
            "FILE={file_name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let (time, voltage) = last_vout(&csv);
        assert!((time - 4e-9).abs() < 1e-18, "resumed stop time: {time}");
        assert!((voltage - 0.5).abs() < 1e-9, "resumed output: {voltage}");
        assert_eq!(std::fs::read(input).unwrap(), saved);
    }
}

#[test]
fn xyce_restart_rejects_namespace_escape_and_cli_checkpoint_conflict() {
    let dir = test_dir("restart_safety");
    let escaping = dir.join("escaping.cir");
    std::fs::write(
        &escaping,
        "* unsafe restart namespace\nV1 n 0 1\nR1 n 0 1k\n.TRAN 1n 2n\n.OPTIONS RESTART JOB=../escape INITIAL_INTERVAL=1n\n.END\n",
    )
    .expect("write unsafe restart deck");
    let output = run_rspice(&["--quiet", "run", escaping.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(80));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("one portable filename") || stderr.contains("exactly one file"),
        "restart path refusal should be precise: {stderr}"
    );
    assert!(!dir.parent().unwrap().join("escape0").exists());

    let safe = dir.join("safe.cir");
    std::fs::write(
        &safe,
        "* conflicting restart controls\nV1 n 0 1\nR1 n 0 1k\n.TRAN 1n 2n\n.OPTIONS RESTART JOB=safe INITIAL_INTERVAL=1n\n.END\n",
    )
    .expect("write restart conflict deck");
    let explicit = dir.join("explicit.ckpt");
    let output = run_rspice(&[
        "--quiet",
        "run",
        safe.to_str().unwrap(),
        "--checkpoint",
        explicit.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(80));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot be combined with --checkpoint or --resume"),
        "restart control-plane conflict should be explicit: {stderr}"
    );
    assert!(!explicit.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn xyce_restart_pack_selects_distinct_encodings_and_file_auto_detects_both() {
    let dir = test_dir("restart_pack");
    let packed_deck = dir.join("packed.cir");
    std::fs::write(
        &packed_deck,
        "restart encoding contract\n\
         V1 in 0 PULSE(0 1 0 100p 100p 2n 5n)\n\
         R1 in out 1k\n\
         C1 out 0 1p\n\
         .TRAN 50p 2n\n\
         .OPTIONS RESTART JOB=packed INITIAL_INTERVAL=2n PACK=1\n\
         .END\n",
    )
    .expect("write packed restart deck");
    let unpacked_deck = dir.join("unpacked.cir");
    std::fs::write(
        &unpacked_deck,
        "restart encoding contract\n\
         V1 in 0 PULSE(0 1 0 100p 100p 2n 5n)\n\
         R1 in out 1k\n\
         C1 out 0 1p\n\
         .TRAN 50p 2n\n\
         .OPTIONS RESTART JOB=unpacked INITIAL_INTERVAL=2n PACK=0\n\
         .END\n",
    )
    .expect("write unpacked restart deck");

    for deck in [&packed_deck, &unpacked_deck] {
        let output = run_rspice(&["--quiet", "run", deck.to_str().unwrap()]);
        assert!(
            output.status.success(),
            "checkpoint writer failed for {}: {}",
            deck.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let packed_path = dir.join("packed2e-09");
    let unpacked_path = dir.join("unpacked2e-09");
    let packed_bytes = std::fs::read(&packed_path).expect("read packed checkpoint");
    let unpacked_bytes = std::fs::read(&unpacked_path).expect("read unpacked checkpoint");
    assert!(packed_bytes.starts_with(b"RSPICE-CPACK\0\0\0\0"));
    assert!(unpacked_bytes.starts_with(b"RSPICE-CHECKPOINT "));
    assert_ne!(packed_bytes, unpacked_bytes);
    assert!(
        std::fs::read_dir(&dir).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".rspice-checkpoint.tmp.")),
        "atomic checkpoint temporaries must not remain after successful writes"
    );

    // FILE always auto-detects the envelope. Deliberately author the opposite
    // PACK value to prove it is not used as a decoder selector.
    let packed_resume = dir.join("packed_resume.cir");
    std::fs::write(
        &packed_resume,
        "restart encoding contract\n\
         V1 in 0 PULSE(0 1 0 100p 100p 2n 5n)\n\
         R1 in out 1k\n\
         C1 out 0 1p\n\
         .TRAN 50p 4n\n\
         .OPTIONS RESTART FILE=packed2e-09 PACK=0\n\
         .END\n",
    )
    .expect("write packed resume deck");
    let unpacked_resume = dir.join("unpacked_resume.cir");
    std::fs::write(
        &unpacked_resume,
        "restart encoding contract\n\
         V1 in 0 PULSE(0 1 0 100p 100p 2n 5n)\n\
         R1 in out 1k\n\
         C1 out 0 1p\n\
         .TRAN 50p 4n\n\
         .OPTIONS RESTART FILE=unpacked2e-09 PACK=1\n\
         .END\n",
    )
    .expect("write unpacked resume deck");

    let packed_csv = dir.join("packed.csv");
    let unpacked_csv = dir.join("unpacked.csv");
    for (deck, csv) in [
        (&packed_resume, &packed_csv),
        (&unpacked_resume, &unpacked_csv),
    ] {
        let output = run_rspice(&[
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-o",
            csv.to_str().unwrap(),
            "-f",
            "csv",
        ]);
        assert!(
            output.status.success(),
            "checkpoint reader failed for {}: {}",
            deck.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let packed_final = last_vout(&packed_csv);
    let unpacked_final = last_vout(&unpacked_csv);
    assert_eq!(packed_final.0.to_bits(), unpacked_final.0.to_bits());
    assert_eq!(packed_final.1.to_bits(), unpacked_final.1.to_bits());

    let mut corrupt = packed_bytes;
    corrupt[40] ^= 0x01; // BLAKE3 seal, outside the compressed payload.
    std::fs::write(&packed_path, corrupt).expect("corrupt packed integrity seal");
    let output = run_rspice(&["--quiet", "run", packed_resume.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(80));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("BLAKE3 integrity check failed"),
        "corrupt authored checkpoint must fail closed: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A testbench that ends its own run completes a `--checkpoint` run there
/// and saves no checkpoint, which would have nothing left to resume. Its
/// `$fatal` fails the run as the HDL failure it is, never as a checkpoint
/// error.
#[test]
fn a_checkpointed_testbench_that_ends_its_run_saves_no_checkpoint() {
    let dir = test_dir("ckpt-finish");
    for (task, name, code) in [
        ("$finish", "$finish", Some(0)),
        ("$fatal(1, \"gave up\")", "$fatal", Some(3)),
    ] {
        let model = dir.join("bench.vams");
        std::fs::write(
            &model,
            format!(
                "`timescale 1ns/1ns\nmodule bench;\n\
                 initial begin #5 $display(\"half way\"); #5 {task}; end\nendmodule\n"
            ),
        )
        .expect("write model");
        let deck = dir.join("bench.sp");
        std::fs::write(
            &deck,
            format!(
                "* a testbench beside a resistor\nV1 a 0 1\nR1 a 0 1k\nXtb bench\n\
                 .hdl \"{}\"\n.tran 1n 100n\n.end\n",
                model.display().to_string().replace('\\', "/")
            ),
        )
        .expect("write deck");
        let state = dir.join("state.ckpt");
        let output = run_rspice(&[
            "run",
            deck.to_str().unwrap(),
            "--checkpoint",
            state.to_str().unwrap(),
        ]);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), code, "{task}: {stdout}\n{stderr}");
        assert!(!state.exists(), "{task}: no checkpoint follows the end");
        // The note names the task that ended the run and the line that called it.
        assert!(
            stdout.contains("No checkpoint saved to")
                && stdout.contains(&format!("requested {name} at "))
                && stdout.contains("bench.vams:3 during transient time"),
            "{task}: {stdout}"
        );
        if code == Some(3) {
            assert!(
                stderr.matches("$fatal at ").count() == 1
                    && stderr.contains("Verification failed: HDL $fatal gave up")
                    && !stderr.contains("checkpoint"),
                "{task}: {stderr}"
            );
        }
    }
}

/// A run segmented through --checkpoint/--resume must land on the same
/// final state as one uninterrupted run; resuming against a different deck
/// must be refused.
#[test]
fn checkpoint_resume_matches_uninterrupted_run() {
    let dir = test_dir("ckpt");
    let deck = dir.join("rc.sp");
    std::fs::write(
        &deck,
        "* RC driven by a sine\n\
         V1 in 0 SIN(0 1 100k)\n\
         R1 in out 1k\n\
         C1 out 0 100n\n\
         .tran 10n 20u\n\
         .end\n",
    )
    .expect("write deck");

    let full = dir.join("full.csv");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        full.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(output.status.success());

    let state = dir.join("state.ckpt");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--tran-stop",
        "10u",
        "--checkpoint",
        state.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(state.exists(), "checkpoint file must be written");

    let checkpoint_bytes = usize::try_from(
        std::fs::metadata(&state)
            .expect("checkpoint metadata")
            .len(),
    )
    .expect("checkpoint length fits usize");
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .env(
            "RSPICE_MAX_EXTERNAL_DATA_BYTES",
            checkpoint_bytes.saturating_sub(1).to_string(),
        )
        .args([
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "--resume",
            state.to_str().unwrap(),
        ])
        .output()
        .expect("run resource-limited checkpoint resume");
    assert_eq!(output.status.code(), Some(80));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("configured encoded limit")
            && stderr.contains(&checkpoint_bytes.to_string()),
        "--resume must enforce configured external-data bytes: {stderr}"
    );

    let resumed = dir.join("resumed.csv");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--resume",
        state.to_str().unwrap(),
        "-o",
        resumed.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let (t_full, v_full) = last_vout(&full);
    let (t_seg, v_seg) = last_vout(&resumed);
    assert!((t_full - 2e-5).abs() < 1e-9 && (t_seg - 2e-5).abs() < 1e-9);
    assert!(
        (v_full - v_seg).abs() < 1e-6,
        "segmented run must match the full run: full={v_full}, resumed={v_seg}"
    );

    // Compression is a result-storage consumer, not a solver-state consumer:
    // it must leave the exact checkpoint image and resumed trajectory intact.
    let compressed_state = dir.join("compressed-state.ckpt");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--tran-stop",
        "10u",
        "--checkpoint",
        compressed_state.to_str().unwrap(),
        "--compress",
    ]);
    assert!(
        output.status.success(),
        "compressed checkpoint stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(&compressed_state).expect("read compressed-run checkpoint"),
        std::fs::read(&state).expect("read ordinary checkpoint"),
        "result compression must not alter the exact checkpoint state"
    );

    let compressed_resumed = dir.join("compressed-resumed.csv");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--resume",
        compressed_state.to_str().unwrap(),
        "--compress",
        "-o",
        compressed_resumed.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "compressed resume stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (t_compressed, v_compressed) = last_vout(&compressed_resumed);
    assert!((t_compressed - t_full).abs() < 1e-9);
    assert!(
        (v_full - v_compressed).abs() < 1e-6,
        "compressed segmented run must match the full run: full={v_full}, resumed={v_compressed}"
    );

    // Fingerprint safety: a different deck cannot consume this state.
    let other = dir.join("other.sp");
    std::fs::write(
        &other,
        "* different circuit\nV1 in 0 SIN(0 1 100k)\nR1 in out 2k\nC1 out 0 100n\n.tran 10n 20u\n.end\n",
    )
    .expect("write deck");
    let output = run_rspice(&[
        "--quiet",
        "run",
        other.to_str().unwrap(),
        "--resume",
        state.to_str().unwrap(),
    ]);
    assert_eq!(
        output.status.code(),
        Some(80),
        "mismatched checkpoint must be refused"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("different netlist"),
        "refusal should explain the fingerprint mismatch: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A `--tran-stop` before the deck's own stop interrupts the deck's run there,
/// as a checkpoint taken mid-run does: the run keeps the deck's window, lands on
/// the interruption as on a breakpoint, and the checkpoint holds the step it
/// proposed after it. With a source corner at the interruption, the run
/// uninterrupted lands there too, and checkpointed and resumed it is that run,
/// row for row and to the bit. The second corner, 20 ns later, is inside the
/// restart step the first would take: only a run that knows its own breakpoints
/// past the interruption cuts that step to it.
#[test]
fn a_checkpoint_inside_the_decks_window_resumes_onto_the_uninterrupted_steps() {
    let dir = test_dir("ckpt_window");
    let deck = dir.join("rc.sp");
    std::fs::write(
        &deck,
        "* RC through two close corners\n\
         V1 in 0 PWL(0 0 10u 1 10.02u 0.5 20u 0)\n\
         R1 in out 1k\n\
         C1 out 0 1n\n\
         .tran 10n 20u 0 100n\n\
         .end\n",
    )
    .expect("write deck");
    let rows = |path: &std::path::Path| -> Vec<String> {
        common::delimited_data_text(&std::fs::read_to_string(path).expect("read csv"), b',')
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let run = |args: &[&str]| {
        let mut all = vec![
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "-f",
            "csv",
            "--no-store",
        ];
        all.extend_from_slice(args);
        let output = run_rspice(&all);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let (full, first, resumed) = (
        dir.join("full.csv"),
        dir.join("first.csv"),
        dir.join("resumed.csv"),
    );
    let state = dir.join("state.ckpt");
    run(&["-o", full.to_str().unwrap()]);
    run(&[
        "--tran-stop",
        "10u",
        "--checkpoint",
        state.to_str().unwrap(),
        "-o",
        first.to_str().unwrap(),
    ]);
    run(&[
        "--resume",
        state.to_str().unwrap(),
        "-o",
        resumed.to_str().unwrap(),
    ]);
    // The adaptive mesh can change. Check the prescribed window, step ceiling
    // and both source corners independently of the exact comparison below.
    assert_retained_gaps_at_most(&full, 100e-9);
    let times = csv_times(&full);
    assert_eq!(times.first(), Some(&0.0));
    assert_eq!(times.last(), Some(&20e-6));
    assert!(times.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(times.contains(&10.02e-6), "missed the second PWL corner");
    let (stop, vout) = last_vout(&first);
    assert_eq!(stop, 10e-6);
    // A 0 to 1 V ramp over ten RC time constants ends at 1 - (1 - exp(-10))/10.
    let expected = 1.0 - (1.0 - (-10.0_f64).exp()) / 10.0;
    assert!((vout - expected).abs() < 1e-5, "checkpoint V(out) = {vout}");

    let (full, first, resumed) = (rows(&full), rows(&first), rows(&resumed));
    assert_eq!(
        resumed[1],
        *first.last().unwrap(),
        "the resumed run starts at the checkpoint's row"
    );
    let joined: Vec<&String> = first.iter().chain(&resumed[2..]).collect();
    assert_eq!(joined, full.iter().collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_checkpoint_row_survives_a_corner_one_ulp_above_the_requested_stop() {
    let dir = test_dir("ckpt_roundoff");
    let deck = dir.join("corner.cir");
    std::fs::write(
        &deck,
        "* corner at 2 ns + 1 ns\n\
         V1 in 0 PWL(0 0 3.0000000000000004e-9 1 4n 0.5 6n 0)\n\
         R1 in 0 1k\n\
         .tran 500p 6n 0 500p\n\
         .end\n",
    )
    .unwrap();
    let state = dir.join("state.ckpt");
    for compress in [false, true] {
        let run = |name: &str, args: &[&str]| {
            let path = dir.join(name);
            let mut cmd = vec![
                "--quiet",
                "run",
                deck.to_str().unwrap(),
                "--no-store",
                "-f",
                "csv",
                "-o",
                path.to_str().unwrap(),
            ];
            if compress {
                cmd.push("--compress");
            }
            cmd.extend_from_slice(args);
            let output = run_rspice(&cmd);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            csv_times(&path)
        };
        let first = run(
            "first.csv",
            &["--tran-stop", "3n", "--checkpoint", state.to_str().unwrap()],
        );
        let second = run("second.csv", &["--resume", state.to_str().unwrap()]);
        assert_eq!(second[0], 3e-9_f64.next_up());
        assert_eq!(first.last(), second.first());
    }
}

/// A run checkpointed inside its window and resumed into the same output appends to the results
/// store beside it, so the resumed output, its measures and its store are the uninterrupted run's.
/// A store no checkpointed run of the deck wrote is replaced by the resumed run's own, with a note.
#[test]
fn a_resume_into_the_same_output_appends_to_its_store_and_publishes_the_whole_run() {
    let dir = test_dir("ckpt_store_append");
    let deck = dir.join("rc.sp");
    std::fs::write(
        &deck,
        "* RC through two close corners\n\
         V1 in 0 PWL(0 0 10u 1 10.02u 0.5 20u 0)\n\
         R1 in out 1k\n\
         C1 out 0 1n\n\
         .tran 10n 20u 0 100n\n\
         .meas tran peak MAX V(out)\n\
         .meas tran half WHEN V(out)=0.5 CROSS=1\n\
         .meas tran mean AVG V(out)\n\
         .meas tran area INTEG V(out)\n\
         .end\n",
    )
    .expect("write deck");
    let summary = dir.join("summary.json");
    let run = |args: &[&str]| -> (serde_json::Value, String) {
        let mut all = vec![
            "--quiet",
            "run",
            deck.to_str().unwrap(),
            "--summary",
            summary.to_str().unwrap(),
        ];
        all.extend_from_slice(args);
        let output = run_rspice(&all);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{args:?}: {stderr}");
        (common::read_json(&summary), stderr)
    };
    let (whole, out, state) = (
        dir.join("whole.raw"),
        dir.join("out.raw"),
        dir.join("state.ckpt"),
    );
    let (uninterrupted, _) = run(&["-o", whole.to_str().unwrap()]);
    let (first, _) = run(&[
        "--tran-stop",
        "10u",
        "--checkpoint",
        state.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    let (resumed, _) = run(&[
        "--resume",
        state.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert_eq!(
        std::fs::read(&out).unwrap(),
        std::fs::read(&whole).unwrap(),
        "the resumed rawfile is the uninterrupted run's"
    );
    assert_eq!(
        resumed["runs"][0]["measurements"],
        uninterrupted["runs"][0]["measurements"]
    );
    let store = |summary: &serde_json::Value| {
        let store = &summary["stores"][0];
        (store["rows"].clone(), store["digest"].clone())
    };
    assert_eq!(store(&resumed), store(&uninterrupted));
    let total = store(&uninterrupted).0.as_u64().unwrap();
    let prefix = store(&first).0.as_u64().unwrap();
    assert!(prefix > 1 && prefix < total);
    assert_eq!(
        resumed["stores"][0]["path"].as_str(),
        dir.join("out.rsr").to_str()
    );

    // Resumed again from the same checkpoint, the run replaces the rows after it, which the
    // first resume wrote, with the same rows.
    let (again, _) = run(&[
        "--resume",
        state.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&whole).unwrap());
    assert_eq!(store(&again), store(&uninterrupted));

    // A store that no checkpointed run of this deck wrote is replaced by the resumed run's own,
    // which starts at the checkpoint.
    run(&["-o", out.to_str().unwrap()]);
    let (own, stderr) = run(&[
        "--resume",
        state.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        stderr.contains("is not the store of the run the checkpoint continues"),
        "{stderr}"
    );
    // The checkpoint row belongs to both segments.
    assert_eq!(store(&own).0, total - prefix + 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compression_uses_static_solver_ceiling_across_widened_checkpoint_resume() {
    let dir = test_dir("compression_interval_ceiling");
    let deck = dir.join("rc.sp");
    std::fs::write(
        &deck,
        "compression interval ceiling\n\
         V1 in 0 SIN(0 1 100meg)\n\
         R1 in out 1k\n\
         C1 out 0 1p\n\
         .tran 10n 20n\n\
         .end\n",
    )
    .expect("write compression interval deck");

    let first_csv = dir.join("first.csv");
    let first_checkpoint = dir.join("first.ckpt");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--tran-stop",
        "10n",
        "--max-step",
        "2n",
        "--checkpoint",
        first_checkpoint.to_str().unwrap(),
        "-o",
        first_csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "ordinary first segment failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let compressed_first_csv = dir.join("compressed-first.csv");
    let compressed_first_checkpoint = dir.join("compressed-first.ckpt");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--tran-stop",
        "10n",
        "--max-step",
        "2n",
        "--checkpoint",
        compressed_first_checkpoint.to_str().unwrap(),
        "--compress",
        "-o",
        compressed_first_csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "compressed first segment failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(&compressed_first_checkpoint).expect("read compressed first checkpoint"),
        std::fs::read(&first_checkpoint).expect("read ordinary first checkpoint"),
        "compression must preserve byte-exact solver state at the 2ns ceiling"
    );
    assert_retained_gaps_at_most(&first_csv, 2.0e-9);
    assert_retained_gaps_at_most(&compressed_first_csv, 2.0e-9);

    let resumed_csv = dir.join("resumed.csv");
    let resumed_checkpoint = dir.join("resumed.ckpt");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--resume",
        first_checkpoint.to_str().unwrap(),
        "--max-step",
        "4n",
        "--checkpoint",
        resumed_checkpoint.to_str().unwrap(),
        "-o",
        resumed_csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "ordinary widened resume failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let compressed_resumed_csv = dir.join("compressed-resumed.csv");
    let compressed_resumed_checkpoint = dir.join("compressed-resumed.ckpt");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--resume",
        compressed_first_checkpoint.to_str().unwrap(),
        "--max-step",
        "4n",
        "--checkpoint",
        compressed_resumed_checkpoint.to_str().unwrap(),
        "--compress",
        "-o",
        compressed_resumed_csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "compressed widened resume failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read(&compressed_resumed_checkpoint).expect("read compressed resumed checkpoint"),
        std::fs::read(&resumed_checkpoint).expect("read ordinary resumed checkpoint"),
        "compression must preserve byte-exact solver state after widening the ceiling to 4ns"
    );
    let ordinary_final = last_vout(&resumed_csv);
    let compressed_final = last_vout(&compressed_resumed_csv);
    assert_eq!(ordinary_final.0.to_bits(), compressed_final.0.to_bits());
    assert_eq!(ordinary_final.1.to_bits(), compressed_final.1.to_bits());
    assert_retained_gaps_at_most(&resumed_csv, 4.0e-9);
    assert_retained_gaps_at_most(&compressed_resumed_csv, 4.0e-9);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Series 50Ω two-port at Z0 = 50Ω: S11 = 1/3 and S21 = 2/3, exactly and
/// at every frequency.
#[test]
fn sparam_matches_series_resistor_analytics() {
    let dir = test_dir("sparam");
    let deck = dir.join("twoport.sp");
    std::fs::write(
        &deck,
        "* series 50 ohm two-port\nR1 p1 p2 50\n.ac lin 3 1k 100k\n.end\n",
    )
    .expect("write deck");

    let s2p = dir.join("out.s2p");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "--sparam",
        "p1,0,p2,0",
        "-o",
        s2p.to_str().unwrap(),
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let text = std::fs::read_to_string(&s2p).expect("touchstone file");
    assert!(text.contains("# HZ S RI R 50"), "touchstone header: {text}");
    for line in text.lines().filter(|l| !l.starts_with(['!', '#'])) {
        let fields: Vec<f64> = line
            .split_whitespace()
            .map(|f| f.parse().expect("numeric"))
            .collect();
        assert_eq!(fields.len(), 9, "freq + 4 complex pairs: {line}");
        let (s11re, s21re, s12re, s22re) = (fields[1], fields[3], fields[5], fields[7]);
        assert!((s11re - 1.0 / 3.0).abs() < 1e-9, "S11: {line}");
        assert!((s21re - 2.0 / 3.0).abs() < 1e-9, "S21: {line}");
        assert!((s12re - s21re).abs() < 1e-12, "reciprocity: {line}");
        assert!((s22re - s11re).abs() < 1e-12, "symmetry: {line}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn configured_sparam_exports_complete_model_endpoints_in_every_format() {
    let directory = test_dir("configured_sp_finish");
    let model = directory.join("sp_finish.va");
    std::fs::write(
        &model,
        r#"module sp_finish(p,n);
inout p,n; electrical p,n;
parameter integer early=1;
real conductance;
analog begin
    @(initial_step) conductance=0.02;
    @(final_step) begin conductance=0.04; $finish(2); end
    if (early && analysis("ac") && !analysis("static")) $finish(1);
    I(p,n)<+conductance*V(p,n);
end
endmodule"#,
    )
    .unwrap();
    let deck = directory.join("sp.cir");
    for early in [true, false] {
        std::fs::write(&deck, format!(
            "* Configured asymmetric ports\nX1 p1 p2 sp_finish early={}\nRload p2 0 50\n.va \"{}\" sp_finish\n.ac lin 3 10 30\n.end\n",
            usize::from(early), model.display().to_string().replace('\\', "/"),
        )).unwrap();
        let expected_frequencies = if early {
            vec![10.0]
        } else {
            vec![10.0, 20.0, 30.0]
        };
        for format in ["csv", "json", "s2p"] {
            let output_path = directory.join(format!("sp-{early}.{format}"));
            let output = run_rspice(&[
                "--quiet",
                "run",
                deck.to_str().unwrap(),
                "--sparam",
                "p1,0,p2,0",
                "-o",
                output_path.to_str().unwrap(),
                "-f",
                if format == "s2p" { "csv" } else { format },
            ]);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let source = std::fs::read_to_string(&output_path).unwrap();
            let rows = if format == "json" {
                let document: serde_json::Value = serde_json::from_str(&source).unwrap();
                assert_eq!(document["pointCount"], expected_frequencies.len());
                let frequencies = document["axes"][0]["values"]["values"].as_array().unwrap();
                let signals = document["signals"].as_array().unwrap();
                (0..expected_frequencies.len())
                    .map(|index| {
                        let mut values = vec![frequencies[index].as_f64().unwrap()];
                        for name in ["s(1,1)", "s(2,1)", "s(1,2)", "s(2,2)"] {
                            let signal = signals
                                .iter()
                                .find(|signal| signal["descriptor"]["canonicalName"] == name)
                                .unwrap();
                            let sample = &signal["values"]["samples"][index];
                            values.push(sample["real"].as_f64().unwrap());
                            values.push(sample["imaginary"].as_f64().unwrap());
                        }
                        values
                    })
                    .collect::<Vec<_>>()
            } else {
                source
                    .lines()
                    .filter(|line| !line.starts_with(['!', '#']) && !line.starts_with("frequency"))
                    .map(|line| {
                        line.split(|c: char| c == ',' || c.is_whitespace())
                            .filter(|value| !value.is_empty())
                            .map(|value| value.parse::<f64>().unwrap())
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                rows.len(),
                expected_frequencies.len(),
                "{format}, early={early}"
            );
            for (index, row) in rows.iter().enumerate() {
                assert_eq!(row.len(), if format == "csv" { 11 } else { 9 });
                if format == "csv" {
                    assert_eq!(&row[9..], &[50.0, 50.0]);
                }
                assert_eq!(row[0], expected_frequencies[index]);
                let expected = if index + 1 == rows.len() {
                    [0.0, 0.5, 0.5, -0.25]
                } else {
                    [0.2, 0.4, 0.4, -0.2]
                };
                for (column, expected) in expected.iter().enumerate() {
                    assert!(
                        (row[2 * column + 1] - expected).abs() < 1e-10,
                        "{format}, early={early}, row={row:?}"
                    );
                    assert!(row[2 * column + 2].abs() < 1e-10);
                }
            }
        }
    }
}

#[test]
fn native_sp_card_matches_series_resistor_analytics() {
    let dir = test_dir("native_sp");
    let deck = dir.join("twoport_native_sp.cir");
    std::fs::write(
        &deck,
        "* native .sp two-port\n\
         V1 p1 0 dc 0 ac 1 portnum 1 z0 50\n\
         R1 p1 p2 50\n\
         V2 p2 0 dc 0 ac 0 portnum 2 z0 50\n\
         .sp lin 3 1k 100k\n\
         .end\n",
    )
    .expect("write deck");

    let csv = dir.join("out.csv");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        csv.to_str().unwrap(),
        "-f",
        "csv",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let text = std::fs::read_to_string(&csv).expect("csv output");
    let text = common::delimited_data_text(&text, b',');
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().expect("header").split(',').collect();
    let idx = |name: &str| {
        header
            .iter()
            .position(|column| *column == name)
            .unwrap_or_else(|| panic!("missing {name} in header {header:?}"))
    };
    let s11_re = idx("Re(S_1_1)");
    let s21_re = idx("Re(S_2_1)");
    let s12_re = idx("Re(S_1_2)");
    let s22_re = idx("Re(S_2_2)");

    for line in lines {
        let fields: Vec<f64> = line
            .split(',')
            .map(|field| field.parse().expect("numeric csv field"))
            .collect();
        assert!((fields[s11_re] - 1.0 / 3.0).abs() < 1e-9, "S11: {line}");
        assert!((fields[s21_re] - 2.0 / 3.0).abs() < 1e-9, "S21: {line}");
        assert!(
            (fields[s12_re] - fields[s21_re]).abs() < 1e-12,
            "reciprocity: {line}"
        );
        assert!(
            (fields[s22_re] - fields[s11_re]).abs() < 1e-12,
            "symmetry: {line}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The typed `.SP` document carries the whole scattering matrix, not a matrix
/// the CLI re-assembled beside the one the engine produced.
#[test]
fn native_sp_typed_document_carries_every_matrix_entry() {
    let dir = test_dir("native_sp_document");
    let deck = dir.join("twoport_native_sp.cir");
    std::fs::write(
        &deck,
        "* native .sp two-port\n\
         V1 p1 0 dc 0 ac 1 portnum 1 z0 50\n\
         R1 p1 p2 50\n\
         V2 p2 0 dc 0 ac 0 portnum 2 z0 50\n\
         .sp lin 3 1k 100k\n\
         .end\n",
    )
    .expect("write deck");

    let requested = dir.join("out.json");
    let output = run_rspice(&[
        "--quiet",
        "run",
        deck.to_str().unwrap(),
        "-o",
        requested.to_str().unwrap(),
        "-f",
        "json",
    ]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&requested).expect("typed .SP document"))
            .expect("valid JSON");
    assert_eq!(document["resultKind"], "sp");
    let sample = |name: &str, part: &str| -> f64 {
        document["signals"]
            .as_array()
            .expect("signals array")
            .iter()
            .find(|signal| signal["descriptor"]["canonicalName"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("missing {name} in {document:#}"))["values"]["samples"][0]
            [part]
            .as_f64()
            .unwrap_or_else(|| panic!("missing {part} of {name}"))
    };
    // A matched 50 ohm series resistor between two 50 ohm ports: S11 = S22 =
    // 1/3, S21 = S12 = 2/3. Every entry has to be present -- a document that
    // repeated one diagonal entry and zero-filled the rest would still be a
    // well-formed document.
    for name in ["s(1,1)", "s(2,2)"] {
        assert!(
            (sample(name, "real") - 1.0 / 3.0).abs() < 1e-9,
            "{name} real part is {}",
            sample(name, "real")
        );
    }
    for name in ["s(2,1)", "s(1,2)"] {
        assert!(
            (sample(name, "real") - 2.0 / 3.0).abs() < 1e-9,
            "{name} real part is {}",
            sample(name, "real")
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
