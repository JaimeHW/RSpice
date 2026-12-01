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

/// One code of a `bits`-deep sample's container, in full-scale units: LTspice reads 8 bits
/// and fewer as offset binary over 127, and a wider container over 2^(width - 1).
fn container_code(bits: u32) -> f64 {
    match bits.div_ceil(8) {
        1 => 1.0 / 127.0,
        bytes => 2f64.powi(1 - 8 * bytes as i32),
    }
}

/// One code of a `bits`-deep sample: the container's codes a cleared low bit spans.
fn code(bits: u32) -> f64 {
    let width = bits.div_ceil(8) * 8;
    container_code(bits) * f64::from(1u32 << (width - bits))
}

#[test]
fn a_wave_file_plays_back_through_wavefile_at_every_depth() {
    let ramp = |time: f64| 0.9 - 18.0 * time;
    let mut deck = String::from(
        "* ramps\nV1 a 0 PWL(0 -0.95 0.1 0.95)\nV2 b 0 PWL(0 0.9 0.1 -0.9)\nR1 a 0 1k\nR2 b 0 1k\n\
         .tran 0 0.1\n",
    );
    for bits in 1..=32 {
        deck.push_str(&format!(".wave d{bits}.wav {bits} 200 V(a) V(b)\n"));
    }
    deck.push_str(".end\n");
    let written = run(&deck, 0.1).expect("the run solves");
    assert_eq!(written.wave_files.len(), 32);

    let directory =
        std::env::temp_dir().join(format!("rspice-wave-round-trip-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a temporary folder");
    let mut replay = String::from("* replay\n");
    for (bits, file) in (1..=32).zip(&written.wave_files) {
        let path = directory.join(file.file.as_str());
        std::fs::write(&path, &file.bytes).expect("the file is written");
        let path = path.display().to_string().replace('\\', "/");
        replay.push_str(&format!(
            "V{bits} x{bits} 0 wavefile=\"{path}\" chan=1\nR{bits} x{bits} 0 1k\n"
        ));
    }
    replay.push_str(".tran 0 0.1\n.end\n");
    let played = run(&replay, 0.1);
    let _ = std::fs::remove_dir_all(&directory);
    let played = played.expect("the files play");

    for (bits, index) in (1..=32).zip(0..) {
        let data = file(&written, index);
        assert_eq!(data.format().bits(), bits as u16);
        let x = voltage(&played, &format!("x{bits}"));
        for frame in 0..data.frames() {
            let time = frame as f64 / 200.0;
            let back = at(&played, x, time);
            assert!(
                (back - data.sample(frame, 1)).abs() < 1e-12,
                "{bits} bits, frame {frame}: the source plays {back}, the file holds {}",
                data.sample(frame, 1)
            );
            // LTspice writes a 16-, 24- or 32-bit container's full scale as 2^(n-1) - 1 and
            // reads it as 2^(n-1), so beside one code of rounding a value comes back up to |v|
            // container codes short; its 8-bit files write and read over 127 alike.
            let value = ramp(time);
            assert!(
                (back - value).abs() <= code(bits) + value.abs() * container_code(bits),
                "{bits} bits, frame {frame}: {back} against {value}"
            );
        }
    }
}

#[test]
fn a_wavefile_channel_the_file_lacks_is_refused() {
    let written = run(
        &format!("{DIVIDER}.tran 0 20m\n.wave two.wav 16 1000 V(a) V(b)\n.end\n"),
        20e-3,
    )
    .expect("the run solves");
    let directory =
        std::env::temp_dir().join(format!("rspice-wavefile-channel-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a temporary folder");
    let path = directory.join("two.wav");
    std::fs::write(&path, &written.wave_files[0].bytes).expect("the file is written");
    let path = path.display().to_string().replace('\\', "/");
    let error = run(
        &format!("* replay\nV1 x 0 wavefile=\"{path}\" chan=2\nR1 x 0 1k\n.tran 0 20m\n.end\n"),
        20e-3,
    );
    let _ = std::fs::remove_dir_all(&directory);
    let error = error.expect_err("channel 2 of two");
    assert!(
        error.contains("the file holds 2 channels, 0 and 1, and has no channel 2"),
        "{error}"
    );
    let error = run(
        "* half\nV1 x 0 wavefile=two.wav chan=1.5\nR1 x 0 1k\n.tran 0 20m\n.end\n",
        20e-3,
    )
    .expect_err("channel 1.5");
    assert!(error.contains("CHAN=1.5 names no channel"), "{error}");
}
