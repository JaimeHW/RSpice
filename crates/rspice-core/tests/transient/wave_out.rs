//! `.WAVE`: the run writes each card's PCM file from the points it accepts, a sample at the
//! `.TRAN` start time and every 1/rate after it, read off the step around it.

use std::io::Cursor;

use rspice_core::ResourceLimits;
use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::io::wav::{WavData, read_wav};
use rspice_core::netlist::Netlist;

const DIVIDER: &str = "* divider\nV1 a 0 SIN(0 0.8 50)\nR1 a b 2\nR2 b 0 2\n";

fn run(deck: &str, tstop: f64) -> Result<TransientResult, String> {
    let netlist = Netlist::parse(deck).map_err(|error| error.to_string())?;
    Engine::new(SimulationConfig::default())
        .run_tran(&netlist, tstop, 1e-4)
        .map_err(|error| error.to_string())
}

fn file(result: &TransientResult, index: usize) -> WavData {
    read_wav(
        &mut Cursor::new(&result.wave_files[index].bytes),
        ResourceLimits::default(),
    )
    .expect("the file reads back")
}

/// `values` at `when`, on the line between the result's points either side.
fn at(result: &TransientResult, values: &[f64], when: f64) -> f64 {
    let time = &result.time;
    let after = time.partition_point(|&t| t < when).min(time.len() - 1);
    if after == 0 || time[after] == when {
        return values[after];
    }
    let fraction = (when - time[after - 1]) / (time[after] - time[after - 1]);
    values[after - 1] + fraction * (values[after] - values[after - 1])
}

fn voltage<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let node = result
        .node_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .expect("the node is named");
    &result.voltages[node]
}

#[test]
fn a_wave_file_samples_each_channel_at_its_rate() {
    let result = run(
        &format!(
            "{DIVIDER}.tran 0 20m\n.wave out.wav 16 1000 V(a) I(R1) V(a,b) {{V(b)*4}}\n.end\n"
        ),
        20e-3,
    )
    .expect("the run solves");
    let [wave] = result.wave_files.as_slice() else {
        panic!("one file: {:?}", result.wave_files.len())
    };
    assert_eq!(wave.file.as_str(), "out.wav");
    let data = file(&result, 0);
    assert_eq!(
        (
            data.format().channels(),
            data.format().sample_rate(),
            data.format().bits()
        ),
        (4, 1000, 16)
    );
    // Twenty additions of 0.001 pass 0.02, so the sample due at 20 ms is not written, as
    // LTspice does not write it.
    assert_eq!(
        data.frames(),
        20,
        "a sample at 0 ms and at each ms to 19 ms"
    );
    let a = voltage(&result, "a");
    for frame in 0..data.frames() {
        let time = frame as f64 / 1000.0;
        let v = at(&result, a, time);
        // Within a code of the run's own V(a) on the same line, and of the source itself.
        for (channel, expected) in [
            (0, v),
            (1, v / 4.0),
            (2, v / 2.0),
            (3, (2.0 * v).clamp(-1.0, 1.0)),
        ] {
            // The code read back against the code full scale gives the value: within one.
            let code = data.sample(frame, channel) * 32768.0;
            assert!(
                (code - expected * 32767.0).abs() <= 1.0,
                "frame {frame} channel {channel}: code {code} against {expected}"
            );
        }
        let source = 0.8 * (2.0 * std::f64::consts::PI * 50.0 * time).sin();
        assert!((v - source).abs() < 2e-3, "{time}: {v} against {source}");
    }
    assert!(
        (0..data.frames()).any(|frame| data.sample(frame, 3) == 32767.0 / 32768.0),
        "4 V(b) peaks at 1.6 V and clips at full scale"
    );
}

#[test]
fn a_sample_does_not_depend_on_what_the_run_saves() {
    let deck = |save: &str| {
        format!("{DIVIDER}.tran 0 20m\n{save}.wave out.wav 24 2000 V(a) I(R1)\n.end\n")
    };
    let all = run(&deck(""), 20e-3).expect("the run solves");
    let saved = run(&deck(".save V(b)\n"), 20e-3).expect("the run solves");
    assert!(
        saved.voltages.iter().any(Vec::is_empty),
        "V(a) is not saved"
    );
    assert_eq!(all.wave_files, saved.wave_files);
}

#[test]
fn a_wave_file_starts_at_the_tran_start_time() {
    let result = run(
        &format!("{DIVIDER}.tran 0 20m 5m\n.wave late.wav 32 1000 V(a)\n.end\n"),
        20e-3,
    )
    .expect("the run solves");
    let data = file(&result, 0);
    assert_eq!(
        data.frames(),
        15,
        "a sample at 5 ms and at each ms to 19 ms"
    );
    let first = 0.8 * (2.0 * std::f64::consts::PI * 50.0 * 5e-3).sin();
    assert!(
        (data.sample(0, 0) - first).abs() < 2e-3,
        "{}",
        data.sample(0, 0)
    );
}

#[test]
fn a_signal_the_circuit_lacks_is_refused_before_the_run() {
    for (signal, reason) in [
        (
            "V(nope)",
            "reads the node nope, which the circuit does not have",
        ),
        (
            "I(R9)",
            "reads the current of R9, which the circuit does not have",
        ),
        ("P(R1)", "a WAV channel carries a voltage or a current only"),
    ] {
        let error = run(
            &format!("{DIVIDER}.tran 0 20m\n.wave out.wav 8 1000 {signal}\n.end\n"),
            20e-3,
        )
        .expect_err(signal);
        assert!(
            error
                .to_ascii_lowercase()
                .contains(&reason.to_ascii_lowercase()),
            "{signal}: {error}"
        );
        assert!(error.contains(".WAVE out.wav"), "{signal}: {error}");
    }
}

#[test]
fn a_file_larger_than_the_result_budget_is_refused_before_the_run() {
    let netlist = Netlist::parse(&format!(
        "{DIVIDER}.tran 0 1\n.wave big.wav 8 4294967295 V(a)\n.end\n"
    ))
    .expect("the deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1.0, 1e-3)
        .expect_err("4294967296 samples")
        .to_string();
    assert!(error.contains("more than a WAV file holds"), "{error}");
}
