//! The N-port block in harmonic balance, periodic AC, periodic noise and the
//! quasi-periodic analyses: its file at every harmonic, mix and sideband,
//! against the network the file describes.

use num_complex::Complex64;
use rspice_core::analysis::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::engine::{Engine, HbAnalysisResult, SimulationConfig};
use rspice_core::netlist::Netlist;

const F0: f64 = 1.0e6;

/// A file the block reads, registered under a name of its own for the
/// test's life.
struct DataFile(String);

impl DataFile {
    fn new(name: &str, contents: &str) -> Self {
        rspice_core::xspice::register_data_file(name, contents).expect("the file registers");
        Self(name.to_owned())
    }
}

impl Drop for DataFile {
    fn drop(&mut self) {
        let _ = rspice_core::xspice::unregister_data_file(&self.0);
    }
}

fn c(re: f64, im: f64) -> Complex64 {
    Complex64::new(re, im)
}

/// `[S11, S12, S21, S22]` at 50 Ω from a chain matrix.
fn from_chain(a: Complex64, b: Complex64, cc: Complex64, d: Complex64) -> [Complex64; 4] {
    let z0 = 50.0;
    let delta = a + b / z0 + cc * z0 + d;
    [
        (a + b / z0 - cc * z0 - d) / delta,
        (a * d - b * cc) * 2.0 / delta,
        c(2.0, 0.0) / delta,
        (-a + b / z0 - cc * z0 + d) / delta,
    ]
}

/// 200 Ω across port 1, then 10 Ω and 100 nH in series, then 20 pF across
/// port 2.
const PAD: &str = "R2 a 0 200\nR1 a x 10\nL1 x b 100n\nC1 b 0 20p\n";

fn pad(f: f64) -> [Complex64; 4] {
    let w = std::f64::consts::TAU * f;
    let one = c(1.0, 0.0);
    let (y1, z, y2) = (c(1.0 / 200.0, 0.0), c(10.0, w * 100e-9), c(0.0, w * 20e-12));
    from_chain(one + z * y2, z, y1 + (y1 * z + one) * y2, y1 * z + one)
}

/// A Touchstone 1.0 file of the pad at 0 to 10 MHz in 1 MHz steps, so every
/// harmonic of 1 MHz up to the tenth is one of its points.
fn pad_file() -> String {
    pad_file_at((0..=10).map(|k| k as f64 * F0))
}

/// A Touchstone 1.0 file of the pad at `frequencies`, which rise.
fn pad_file_at(frequencies: impl IntoIterator<Item = f64>) -> String {
    let mut text = String::from("! generated\n# Hz S RI R 50\n");
    for f in frequencies {
        let [s11, s12, s21, s22] = pad(f);
        text += &format!(
            "{f:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e}\n",
            s11.re, s11.im, s21.re, s21.im, s12.re, s12.im, s22.re, s22.im
        );
    }
    text
}

/// A diode behind the pad, or behind the block, driven hard enough that its
/// harmonics reach the tenth.
fn diode_deck(network: &str) -> Netlist {
    let deck = format!(
        "pad and diode\nV1 1 0 SIN(0 3 1meg)\nRs 1 a 50\n{network}D1 b 0 diod\nRL b 0 75\n\
         .model diod d\n.end\n"
    );
    Netlist::parse(&deck).expect("deck parses")
}

fn harmonics(result: &HbAnalysisResult, node: &str) -> Vec<Complex64> {
    result
        .result
        .spectral_voltages
        .iter()
        .find(|spectrum| spectrum.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("missing HB node '{node}'"))
        .coefficients
        .clone()
}

#[test]
fn harmonic_balance_reads_the_file_at_every_harmonic() {
    let file = DataFile::new("nport-hb-pad.s2p", &pad_file());
    // Both orbits are solved to rounding, so they differ only by the file.
    let config = || HbConfig::new(F0).with_harmonics(10).with_tolerance(1e-12);
    let engine = Engine::new(SimulationConfig::default());
    let lumped = engine
        .run_hb(&diode_deck(PAD), config())
        .expect("HB of the pad runs");
    let block = engine
        .run_hb(
            &diode_deck(&format!(
                "S1 a b 0 pad\n.model pad S TSTONEFILE={}\n",
                file.0
            )),
            config(),
        )
        .expect("HB of the block runs");
    let (want, got) = (harmonics(&lumped, "b"), harmonics(&block, "b"));
    let scale = want[1].norm();
    for (k, (want, got)) in want.iter().zip(&got).enumerate() {
        assert!(
            (got - want).norm() < 1e-9 * scale,
            "v(b) harmonic {k}: block {got}, network {want}"
        );
    }
}

/// A resistive pi pad, flat in frequency, so the file is exact at every
/// sideband and not only at its points.
const PI_PAD: &str = "Ra a 0 150\nRb a b 37\nRc b 0 150\n";

fn pi_pad(_: f64) -> [Complex64; 4] {
    let one = c(1.0, 0.0);
    let (y, z) = (c(1.0 / 150.0, 0.0), c(37.0, 0.0));
    from_chain(one + z * y, z, y + (y * z + one) * y, y * z + one)
}

fn pi_file() -> String {
    let mut text = String::from("! generated\n# Hz S RI R 50\n");
    for f in [0.0, 1e8] {
        let [s11, s12, s21, s22] = pi_pad(f);
        text += &format!(
            "{f:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e}\n",
            s11.re, s11.im, s21.re, s21.im, s12.re, s12.im, s22.re, s22.im
        );
    }
    text
}

#[test]
fn periodic_ac_reads_the_file_at_every_sideband() {
    let file = DataFile::new("nport-pac-pi.s2p", &pi_file());
    let pac = |netlist: &Netlist| {
        Engine::new(SimulationConfig::default())
            .run_pac(
                netlist,
                PacConfig::new()
                    .with_fundamental(F0)
                    .with_sweep(10e3, 10e3, 1)
                    .with_sweep_type(PacSweepType::Linear)
                    .with_sidebands(-2, 2)
                    .with_input_source("V1")
                    .with_output_node("b")
                    .with_tolerances(1e-12, 1e-12),
            )
            .expect("PAC runs")
    };
    let lumped = pac(&diode_deck(PI_PAD));
    let block = pac(&diode_deck(&format!(
        "S1 a b 0 pi\n.model pi S TSTONEFILE={}\n",
        file.0
    )));
    for output in -2..=2 {
        for input in -2..=2 {
            let want = lumped
                .result
                .conversion_matrix
                .get(0, output, input)
                .expect("the network's coefficient");
            let got = block
                .result
                .conversion_matrix
                .get(0, output, input)
                .expect("the block's coefficient");
            assert!(
                (got - want).norm() < 1e-9 * want.norm().max(1e-12),
                "sideband {output} from {input}: block {got}, network {want}"
            );
        }
    }
}

#[test]
fn periodic_noise_reads_the_files_noise_at_every_sideband() {
    let file = DataFile::new("nport-pnoise-pi.s2p", &pi_file());
    let engine = Engine::new(SimulationConfig::default());
    // At 300 kHz the folded sidebands include negative frequencies.
    let offsets = [10e3, 300e3];
    let pnoise = |netlist: &Netlist| {
        engine
            .run_pnoise(netlist, F0, &offsets, "b", None, None, 0)
            .expect("periodic noise runs")
    };
    let lumped = pnoise(&diode_deck(PI_PAD));
    let block = pnoise(&diode_deck(&format!(
        "S1 a b 0 pi\n.model pi S TSTONEFILE={}\n",
        file.0
    )));
    let share = |result: &rspice_core::engine::PnoiseAnalysisResult, names: &[&str]| {
        (0..offsets.len())
            .map(|at| {
                result
                    .contributors
                    .iter()
                    .filter(|(label, _)| {
                        let label = label.to_ascii_lowercase();
                        names
                            .iter()
                            .any(|name| label == *name || label.starts_with(&format!("{name} ")))
                    })
                    .map(|(_, psd)| psd[at])
                    .sum::<f64>()
            })
            .collect::<Vec<_>>()
    };
    let network = share(&lumped, &["ra", "rb", "rc"]);
    let file_noise = share(&block, &["s1"]);
    for at in 0..offsets.len() {
        assert!(network[at] > 0.0, "the network is noisy at {}", offsets[at]);
        assert!(
            (file_noise[at] - network[at]).abs() < 1e-9 * network[at],
            "at {} Hz the block adds {} V²/Hz, the network {}",
            offsets[at],
            file_noise[at],
            network[at]
        );
        let (got, want) = (block.output_noise[at], lumped.output_noise[at]);
        assert!(
            (got - want).abs() < 1e-9 * want,
            "at {} Hz the total is {got} with the block, {want} with the network",
            offsets[at]
        );
    }
    // A block that adds no noise adds none.
    let quiet = pnoise(&diode_deck(&format!(
        "S1 a b 0 pi isnoisy=no\n.model pi S TSTONEFILE={}\n",
        file.0
    )));
    assert!(share(&quiet, &["s1"]).iter().all(|&psd| psd == 0.0));
}

/// Two tones with no common period through the pad into the diode: the file
/// is read at every mix of them, those that fold from negative frequencies
/// among them, and at every sideband of the quasi-periodic small signal.
#[test]
fn quasi_periodic_analyses_read_the_file_at_every_mix() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::engine::{QpacOutput, QpacRequest, QpssConfig};
    const HARMONICS: i32 = 3;
    let tones = [F0, F0 * std::f64::consts::SQRT_2];
    let mut mixes = Vec::new();
    for first in 0..=HARMONICS {
        for second in -HARMONICS..=HARMONICS {
            mixes.push((f64::from(first) * tones[0] + f64::from(second) * tones[1]).abs());
        }
    }
    mixes.push(1.0e7);
    mixes.sort_by(f64::total_cmp);
    mixes.dedup_by(|next, held| *next - *held < 1.0);
    let file = DataFile::new("nport-qpss-pad.s2p", &pad_file_at(mixes));
    let deck = |network: &str| {
        let deck = format!(
            "two tones\nV1 1 2 SIN(0 2 {:e})\nV2 2 0 SIN(0 1.5 {:.17e})\nRs 1 a 50\n{network}\
             D1 b 0 diod\nRL b 0 75\n.model diod d\n.end\n",
            tones[0], tones[1]
        );
        Netlist::parse(&deck).expect("deck parses")
    };
    let engine = Engine::new(SimulationConfig::default());
    let solve = |netlist: &Netlist| {
        let order = HARMONICS as usize;
        let mut config = QpssConfig::new(tones.to_vec(), vec![order, order]);
        config.solver.relative_tolerance = 1e-9;
        let point = engine.run_qpss(netlist, config).expect("QPSS runs");
        let row = point
            .node_names()
            .iter()
            .position(|name| name.eq_ignore_ascii_case("b"))
            .expect("node b");
        let request = QpacRequest {
            offsets_hz: vec![10.0],
            input_source: "V1".into(),
            input_lattice: vec![0, 0],
            output: QpacOutput::Named {
                node: "b".into(),
                reference: "0".into(),
                lattice: vec![1, -1],
            },
            magnitude: 1.0,
            phase_degrees: 0.0,
            solver: Default::default(),
        };
        let pac = engine
            .run_qpac_from_qpss_with_abort(netlist, request, &point, &NoAbort)
            .expect("QPAC runs");
        (point.spectra()[row].clone(), pac.output_transfer[0])
    };
    let (want, want_transfer) = solve(&deck(PAD));
    let (got, got_transfer) = solve(&deck(&format!(
        "S1 a b 0 pad\n.model pad S TSTONEFILE={}\n",
        file.0
    )));
    // Each point is solved to a billionth, so the two differ by a few of
    // those besides the file.
    let scale = want.iter().map(|value| value.norm()).fold(0.0, f64::max);
    assert_eq!(want.len(), got.len());
    for (mix, (want, got)) in want.iter().zip(&got).enumerate() {
        assert!(
            (got - want).norm() < 1e-8 * scale,
            "v(b) mix {mix}: block {got}, network {want}"
        );
    }
    // A sideband stands 10 Hz from a point of the file, where a straight
    // line between two points is the pad's to rounding. The two bias points
    // differ by nanovolts, which change a diode's conductance by 4e-8 of it
    // each.
    assert!(
        (got_transfer - want_transfer).norm() < 1e-6 * want_transfer.norm(),
        "conversion: block {got_transfer}, network {want_transfer}"
    );
}
