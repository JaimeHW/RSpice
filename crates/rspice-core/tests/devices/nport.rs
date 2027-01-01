//! The N-port block: it scatters as its Touchstone file does, renormalised
//! to other ports, stands in for the network the file describes at DC and in
//! AC, is as noisy as a passive network, gives back a file's noise
//! parameters from an S-parameter analysis, and in a transient runs its
//! file's rational model, a delay line's included, from the operating point
//! `.op` gives. Pole-zero analysis and the small-signal analyses around a
//! switch-event orbit run that model too.

use rspice_core::abort_signal::NoAbort;
use rspice_core::engine::PssOperatingPoint;
use rspice_core::netlist::AnalysisCommand;
use rspice_core::{Complex64, Engine, Netlist, SimulationConfig};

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

/// A two-port's scattering matrix `[S11, S12, S21, S22]` at 50 Ω from its
/// chain matrix.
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
const PAD: &str = "R2 p1 0 200\nR1 p1 x 10\nL1 x p2 100n\nC1 p2 0 20p\n";

fn pad(f: f64) -> [Complex64; 4] {
    let w = std::f64::consts::TAU * f;
    let one = c(1.0, 0.0);
    let (y1, z, y2) = (c(1.0 / 200.0, 0.0), c(10.0, w * 100e-9), c(0.0, w * 20e-12));
    from_chain(one + z * y2, z, y1 + (y1 * z + one) * y2, y1 * z + one)
}

/// A Touchstone 1.0 file of `s` at `frequencies`, in real and imaginary
/// parts; a two-port's columns are S11, S21, S12, S22.
fn touchstone(frequencies: &[f64], s: impl Fn(f64) -> [Complex64; 4], noise: &str) -> String {
    let mut text = String::from("! generated\n# Hz S RI R 50\n");
    for &f in frequencies {
        let [s11, s12, s21, s22] = s(f);
        text += &format!(
            "{f:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e} {:.17e}\n",
            s11.re, s11.im, s21.re, s21.im, s12.re, s12.im, s22.re, s22.im
        );
    }
    text + noise
}

fn megahertz(count: usize) -> Vec<f64> {
    (0..=count).map(|k| k as f64 * 1e6).collect()
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn sp_card(netlist: &Netlist) -> AnalysisCommand {
    netlist
        .analyses
        .iter()
        .find(|command| matches!(command, AnalysisCommand::Sp { .. }))
        .expect("the deck has a .SP card")
        .clone()
}

#[test]
fn an_sp_analysis_gives_back_the_file() {
    let file = DataFile::new("nport-sp-pad.s2p", &touchstone(&megahertz(10), pad, ""));
    let deck = format!(
        "block between two ports\nS1 p1 p2 0 pad\n.model pad S TSTONEFILE={}\n\
         .SP LIN 10 1meg 10meg PORT1=(p1) PORT2=(p2)\n.end\n",
        file.0
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let run = engine()
        .run_sp_with_abort(&netlist, &sp_card(&netlist), &NoAbort)
        .expect(".SP runs");
    assert_eq!(run.scattering.data.len(), 10);
    for matrix in &run.scattering.data {
        let want = pad(matrix.frequency);
        for (index, (row, column)) in [(1, 1), (1, 2), (2, 1), (2, 2)].into_iter().enumerate() {
            let got = matrix.get(row, column);
            assert!(
                (got - want[index]).norm() < 1e-9,
                "S{row}{column} at {:e} Hz: got {got}, file {}",
                matrix.frequency,
                want[index]
            );
        }
    }
}

/// At 75 Ω ports the 50 Ω file is renormalised: the block's S is the
/// network's own at 75 Ω.
#[test]
fn an_sp_analysis_at_other_ports_renormalises_the_file() {
    let file = DataFile::new("nport-sp75-pad.s2p", &touchstone(&megahertz(10), pad, ""));
    let run = |network: &str| {
        let deck = format!(
            "75 ohm ports\nP1 p1 0 PORT=1 Z0=75\nP2 p2 0 PORT=2 Z0=75\n{network}\
             .sp lin 10 1meg 10meg\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        engine()
            .run_sp_with_abort(&netlist, &sp_card(&netlist), &NoAbort)
            .expect(".SP runs")
    };
    let lumped = run(PAD);
    let block = run(&format!(
        "S1 p1 p2 0 pad\n.model pad S TSTONEFILE={}\n",
        file.0
    ));
    assert_eq!(block.scattering.data.len(), 10);
    for (got, want) in block.scattering.data.iter().zip(&lumped.scattering.data) {
        for (row, column) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
            let (got, want) = (got.get(row, column), want.get(row, column));
            assert!(
                (got - want).norm() < 1e-9,
                "S{row}{column} at 75 Ω: block {got}, network {want}"
            );
        }
    }
}

/// The pad, or the block that reads its file, between a 50 Ω source and a
/// 75 Ω load, so every entry of S shows.
fn driven(network: &str) -> Netlist {
    let deck = format!("stand-in\nV1 src 0 DC 1 AC 1\nRs src p1 50\n{network}RL p2 0 75\n.end\n");
    Netlist::parse(&deck).expect("deck parses")
}

fn voltage(names: &[String], voltages: &[Complex64], node: &str) -> Complex64 {
    let index = names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no node {node} in {names:?}"));
    voltages[index]
}

#[test]
fn the_block_stands_in_for_its_network_at_dc_and_in_ac() {
    let file = DataFile::new("nport-ac-pad.s2p", &touchstone(&megahertz(10), pad, ""));
    let lumped = driven(PAD);
    let block = driven(&format!(
        "S1 p1 p2 0 pad\n.model pad S TSTONEFILE={}\n",
        file.0
    ));

    let dc = |netlist: &Netlist| {
        let op = engine().run_dc_op(netlist).expect(".OP runs");
        ["p1", "p2"].map(|node| op.try_voltage_named(node).expect("the node has a voltage"))
    };
    let (want, got) = (dc(&lumped), dc(&block));
    for (node, (want, got)) in ["p1", "p2"].iter().zip(want.iter().zip(&got)) {
        assert!(
            (got - want).abs() < 1e-9,
            "v({node}) at DC: block {got}, network {want}"
        );
    }
    // The block takes in what the source gives its two resistors less.
    let (_, report) = engine()
        .run_dc_op_with_report(&block)
        .expect(".OP runs with its report");
    let entry = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("S1"))
        .expect("the report names the block");
    let [v1, v2] = got;
    let expected = v1 * (1.0 - v1) / 50.0 - v2 * v2 / 75.0;
    let power = entry
        .params
        .iter()
        .find(|(name, _)| *name == "power")
        .expect("its power")
        .1;
    assert!((power - expected).abs() < 1e-12, "{power}, not {expected}");

    let frequencies: Vec<f64> = megahertz(10)[1..].to_vec();
    let ac = |netlist: &Netlist| engine().run_ac(netlist, &frequencies).expect(".AC runs");
    for (want, got) in ac(&lumped).iter().zip(&ac(&block)) {
        for node in ["p1", "p2"] {
            let want = voltage(&want.node_names, &want.voltages, node);
            let got = voltage(&got.node_names, &got.voltages, node);
            assert!(
                (got - want).norm() < 1e-9 * want.norm(),
                "v({node}) at {:e} Hz: block {got}, network {want}",
                frequencies[0]
            );
        }
    }
}

/// A resistive pi pad: 150 Ω across each port and 37 Ω between them.
const PI_PAD: &str = "Ra p1 0 150\nRb p1 p2 37\nRc p2 0 150\n";

fn pi_pad(_: f64) -> [Complex64; 4] {
    let one = c(1.0, 0.0);
    let (y, z) = (c(1.0 / 150.0, 0.0), c(37.0, 0.0));
    from_chain(one + z * y, z, y + (y * z + one) * y, y * z + one)
}

fn output_noise(netlist: &Netlist) -> Vec<f64> {
    engine()
        .run_noise_named_with_input_source_and_abort(
            netlist,
            "p2",
            None,
            "V1",
            &[1e6, 1e7],
            300.15,
            &NoAbort,
        )
        .expect(".NOISE runs")
        .iter()
        .map(|point| point.output_noise_density)
        .collect()
}

#[test]
fn a_matched_port_has_thermal_noise_even_if_its_squared_reference_is_out_of_range() {
    for resistance in [1e-175, 1e-160, 50.0, 2e154] {
        let file = DataFile::new(
            "nport-thermal-scale.s1p",
            &format!("# Hz S RI R {resistance:e}\n1e6 0 0\n"),
        );
        let deck = Netlist::parse(&format!(
            "matched load\nV1 in 0 AC 1\nR1 in p2 {resistance:e} noiseless\n\
             S1 p2 0 dut\n.model dut S TSTONEFILE={}\n.end",
            file.0
        ))
        .unwrap();
        let expected = 1.380_649e-23 * 300.15 * resistance;
        for density in output_noise(&deck) {
            assert!((density / expected - 1.0).abs() < 1e-10, "R={resistance:e}");
        }
    }
}

#[test]
fn a_passive_block_is_as_noisy_as_its_network() {
    let file = DataFile::new("nport-noise-pi.s2p", &touchstone(&[1e6, 1e8], pi_pad, ""));
    let card = format!(".model pi S TSTONEFILE={}\n", file.0);
    let lumped = output_noise(&driven(PI_PAD));
    let block = output_noise(&driven(&format!("S1 p1 p2 0 pi\n{card}")));
    for (want, got) in lumped.iter().zip(&block) {
        assert!(
            (got - want).abs() < 1e-9 * want,
            "output noise: block {got} V²/Hz, network {want} V²/Hz"
        );
    }

    // Two copies are two independent networks in parallel.
    let two_pads = format!("{PI_PAD}Rd p1 0 150\nRe p1 p2 37\nRf p2 0 150\n");
    let lumped = output_noise(&driven(&two_pads));
    let block = output_noise(&driven(&format!("S1 p1 p2 0 pi m=2\n{card}")));
    for (want, got) in lumped.iter().zip(&block) {
        assert!(
            (got - want).abs() < 1e-9 * want,
            "two copies' output noise: block {got} V²/Hz, networks {want} V²/Hz"
        );
    }
}

#[test]
fn a_nearly_short_port_preserves_its_small_complex_impedance() {
    for gamma in [
        c(-1.0 + f64::EPSILON / 2.0, f64::EPSILON / 4.0),
        c(0.25, 0.15),
    ] {
        let file = DataFile::new(
            "nport-nearly-short.s2p",
            &format!(
                "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 2\n\
                 [Two-Port Data Order] 21_12\n[Number of Frequencies] 1\n\
                 [Reference] 75 50\n[Network Data]\n1e6 0 0 0 0 0 0 {} {}\n[End]\n",
                gamma.re, gamma.im
            ),
        );
        let deck = Netlist::parse(&format!(
            "matched ports\nS1 a b 0 dut m=2\n.model dut S TSTONEFILE={}\n\
             Ra a 0 37.5\nRb b 0 25\nI1 0 b AC 1\n.end",
            file.0
        ))
        .unwrap();
        // For two parallel copies the matched current drive gives Z0·(1+Γ)/4.
        let expected = (1.0 + gamma) * 12.5;
        let ac = engine().run_ac(&deck, &[1e6]).unwrap();
        let xf = engine()
            .run_swept_transfer_function_with_abort(&deck, "b", None, false, &[1e6], &NoAbort)
            .unwrap();
        for got in [
            voltage(&ac[0].node_names, &ac[0].voltages, "b"),
            xf.sources[0].transfer[0],
        ] {
            assert!(
                (got - expected).norm() < 1e-12 * expected.norm(),
                "{got} vs {expected}"
            );
        }
    }
}

fn lightly_loaded_port_noise(file: &DataFile) -> rspice_core::analysis::NoiseResult {
    let deck = Netlist::parse(&format!(
        "weak loss\nS1 a b 0 dut\n.model dut S TSTONEFILE={}\n\
         Ra a 0 50 noiseless\nRb b 0 1e18 noiseless\nI1 0 b AC 1\n.end",
        file.0
    ))
    .unwrap();
    engine()
        .run_noise_named_with_input_source_and_abort(
            &deck,
            "b",
            None,
            "I1",
            &[1.0],
            300.15,
            &NoAbort,
        )
        .unwrap()
        .remove(0)
}

#[test]
fn nearly_orthogonal_ports_keep_cross_noise_through_the_sum_of_two_taps() {
    let a = 0.384_615_384_615_384_5;
    let b = 0.923_076_923_076_923;
    let d = -0.384_615_384_615_384_25;
    let row = format!("{a} 0 {b} 0 {b} 0 {d} 0");
    // Matched, equally weighted noise waves dissipate 2 - (a+b)² - (b+d)².
    // All three coefficients are exact multiples of 2⁻⁵⁴.
    let scale = 1_i128 << 54;
    let [x, y, z] = [a, b, d].map(|v| (v * scale as f64) as i128);
    let loss =
        (2 * scale * scale - (x + y).pow(2) - (y + z).pow(2)) as f64 / (scale * scale) as f64;
    for (r1, r2, gain) in [(50.0, 50.0, 1e9), (25.0, 100.0, 5e8)] {
        let file = DataFile::new(
            "nport-cross.s2p",
            &format!(
                "[Version] 2.0\n# Hz S RI R 50\n[Number of Ports] 2\n\
                 [Two-Port Data Order] 21_12\n[Number of Frequencies] 2\n\
                 [Reference] {r1} {r2}\n[Network Data]\n1 {row}\n3 {row}\n[End]\n"
            ),
        );
        let deck = Netlist::parse(&format!(
            "matched taps\nS1 p1 p2 0 dut\n.model dut S TSTONEFILE={}\n\
             R1 p1 0 {r1} noiseless\nR2 p2 0 {r2} noiseless\nI1 0 p1 AC 1\n\
             E1 a 0 p1 0 1e9\nE2 out a p2 0 {gain}\n.end",
            file.0
        ))
        .unwrap();
        let points = engine()
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "I1",
                &[1.0, 2.0, 3.0],
                300.15,
                &NoAbort,
            )
            .unwrap();
        let expected = 1.380_649e-23 * 300.15 * r1 * loss * 1e18;
        for point in points {
            assert!((point.output_noise_density / expected - 1.0).abs() < 1e-10);
        }
    }
}

#[test]
fn thermal_loss_survives_a_scattered_row_power_that_rounds_to_one() {
    // The rows are orthogonal, and the matched first port returns no wave.
    // The second port's high impedance makes its small loss observable.
    let r = 0.999_999_999_999_999_9;
    let t = 1.45e-8;
    let file = DataFile::new(
        "nport-weak-loss.s2p",
        &format!("# Hz S RI R 50\n1 {r} 0 {t} 0 -{t} 0 {r} 0\n"),
    );
    let point = lightly_loaded_port_noise(&file);
    let loss = (1.0 - r) * (1.0 + r) - t * t;
    let divisor = (1.0 - r) + (1.0 + r) * 50.0 / 1e18;
    let expected = 4.0 * 1.380_649e-23 * 300.15 * 50.0 * loss / (divisor * divisor);
    assert!((point.output_noise_density / expected - 1.0).abs() < 1e-10);
}

#[test]
fn a_unit_polar_wave_is_lossless_only_at_its_own_sample() {
    for (format, unit, half) in [("MA", "1", "0.5"), ("DB", "0", "-6.020599913279624")] {
        let file = DataFile::new(
            "nport-unit-wave.s1p",
            &format!("# Hz S {format} R 50\n1 {unit} 224\n3 {half} 244\n"),
        );
        let deck = Netlist::parse(&format!(
            "unit wave\nS1 b 0 dut\n.model dut S TSTONEFILE={}\n\
             Rb b 0 50 noiseless\nI1 0 b AC 1\n.end",
            file.0
        ))
        .unwrap();
        let result = engine()
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "b",
                None,
                "I1",
                &[1.0, 2.0, 3.0],
                300.15,
                &NoAbort,
            )
            .unwrap();
        assert_eq!(result[0].output_noise_density, 0.0);
        for (point, magnitude) in result[1..].iter().zip([0.75, 0.5]) {
            let expected = 1.380_649e-23 * 300.15 * 50.0 * (1.0 - magnitude * magnitude);
            assert!((point.output_noise_density / expected - 1.0).abs() < 1e-10);
        }
    }
}

#[test]
fn an_isolated_matched_port_cannot_silence_a_nearly_open_noisy_load() {
    let reflection = 0.999_999_999_999_99;
    let resistance = 50.0 * (1.0 + reflection) / (1.0 - reflection);
    let gain = 1.0 / (1.0 / resistance + 1e-18);
    let expected = 4.0 * 1.380_649e-23 * 300.15 * gain * gain / resistance;
    for other in [0., 1.] {
        let file = DataFile::new(
            "nport-isolated-noise.s2p",
            &format!("# Hz S RI R 50\n1 {other} 0 0 0 0 0 {reflection} 0\n"),
        );
        let point = lightly_loaded_port_noise(&file);
        assert!((point.input_gain_magnitude / gain - 1.0).abs() < 1e-10);
        assert!((point.output_noise_density / expected - 1.0).abs() < 1e-10);
    }
}

#[test]
fn coherent_nport_noise_is_independent_of_port_order() {
    // S = I - 11ᵀ/4 absorbs common mode only. With matched noiseless
    // terminations the four noise voltages are identical, each kT·50/4.
    let file = DataFile::new(
        "nport-common-noise.s4p",
        "# Hz S RI R 50\n\
          1 0.75 0 -0.25 0 -0.25 0 -0.25 0\n\
            -0.25 0 0.75 0 -0.25 0 -0.25 0\n\
            -0.25 0 -0.25 0 0.75 0 -0.25 0\n\
            -0.25 0 -0.25 0 -0.25 0 0.75 0\n",
    );
    // Ea and Ed cancel. Eb and Ec double the common voltage into a 1 MHz low-pass.
    let expected = 1.380_649e-23 * 300.15 * 50.0;
    for (order, gain) in [
        ("a b c d", "1e18"),
        ("a c d b", "-1e18"),
        ("a d c b", "1e18"),
    ] {
        let network = format!(
            "common mode\nS1 {order} 0 block\n.model block S TSTONEFILE={}\n\
             Ra a 0 50 noiseless\nRb b 0 50 noiseless\nRc c 0 50 noiseless\nRd d 0 50 noiseless\n\
             Ea t1 0 a 0 {gain}\nEb t2 t1 b 0 1\nEc t3 t2 c 0 1\nEd t4 t3 0 d {gain}\n\
             Eout drive t4 in 0 1\nRout drive out 50 noiseless\nCout out 0 3.183098861837907n\n",
            file.0
        );
        let deck = Netlist::parse(&format!("{network}V1 in 0 AC 1\n.end\n")).unwrap();
        let point = engine()
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "V1",
                &[1e6],
                300.15,
                &NoAbort,
            )
            .unwrap();
        let check = |label: &str, got: f64, want: f64| {
            assert!(
                (got - want).abs() < 1e-10 * want,
                "{label}, {order}, {gain}: {got:e} vs {want:e}"
            );
        };
        check("NOISE", point[0].output_noise_density, expected / 2.0);
        check("input", point[0].input_referred_density, expected);

        let ports = Netlist::parse(&format!(
            "{network}P1 in 0 PORT=1 Z0=50\nRin in 0 50 noiseless\n\
             P2 out 0 PORT=2 Z0=50\n.sp lin 1 1meg 1meg 1\n.end\n"
        ))
        .unwrap();
        let result = engine()
            .run_sp_with_abort(&ports, &sp_card(&ports), &NoAbort)
            .unwrap();
        let noise = result.port_noise.unwrap();
        let current = noise.points[0].current_correlation[1][1].re;
        check("Cy22", current, expected / 50.0_f64.powi(2));
        check("noise factor", noise.two_port.unwrap()[0].noise_factor, 2.0);

        let state = orbit(&deck);
        let pn = engine()
            .run_pnoise_from_pss_with_abort(&deck, &[0.5e6], "out", None, None, 3, &state, &NoAbort)
            .unwrap();
        check("PNOISE", pn.output_noise[0], expected / 1.25);
    }
}

/// An amplifier's file with noise parameters at 1 and 2 GHz: Fmin in dB,
/// Γopt in magnitude and degrees, and Rn over 50 Ω.
const AMPLIFIER: &str = "! generated\n# GHz S MA R 50\n\
    1 0.3 -40 4.0 120 0.05 60 0.4 -30\n\
    2 0.25 -70 3.5 100 0.06 50 0.35 -50\n\
    1 1.2 0.35 60 0.25\n\
    2 1.5 0.4 90 0.3\n";

#[test]
fn an_sp_analysis_gives_back_the_files_noise_parameters() {
    let file = DataFile::new("nport-noise-amp.s2p", AMPLIFIER);
    // At 16.85 °C the circuit, port 1 among it, is at the 290 K the noise
    // parameters refer to.
    let deck = format!(
        "amplifier\nP1 p1 0 PORT=1 Z0=50\nP2 p2 0 PORT=2 Z0=50\nS1 p1 p2 0 amp\n\
         .model amp S TSTONEFILE={}\n.temp 16.85\n.sp lin 2 1g 2g 1\n.end\n",
        file.0
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let run = engine()
        .run_sp_with_abort(&netlist, &sp_card(&netlist), &NoAbort)
        .expect(".SP DONOISE runs");
    let parameters = run
        .port_noise
        .expect("the card asked for noise")
        .two_port
        .expect("a two-port has noise parameters");
    let file_points = [(1.2, 0.35, 60.0, 0.25), (1.5, 0.4, 90.0, 0.3)];
    for (got, (fmin_db, magnitude, degrees, rn)) in parameters.iter().zip(file_points) {
        let fmin = 10f64.powf(fmin_db / 10.0);
        let gamma_opt = Complex64::from_polar(magnitude, f64::to_radians(degrees));
        let rn = rn * 50.0;
        // The noise factor at a 50 Ω source from the same four numbers.
        let y_opt = (c(1.0, 0.0) - gamma_opt) / (c(1.0, 0.0) + gamma_opt) / 50.0;
        let factor = fmin + rn / (1.0 / 50.0) * (c(1.0 / 50.0, 0.0) - y_opt).norm_sqr();
        assert!(got.valid, "{got:?}");
        assert!(
            (got.minimum_noise_factor - fmin).abs() < 1e-9 * fmin,
            "{got:?}, Fmin {fmin}"
        );
        assert!(
            (got.optimum_source_reflection - gamma_opt).norm() < 1e-9,
            "{got:?}, Γopt {gamma_opt}"
        );
        assert!(
            (got.noise_resistance - rn).abs() < 1e-9 * rn,
            "{got:?}, Rn {rn}"
        );
        assert!(
            (got.noise_factor - factor).abs() < 1e-9 * factor,
            "{got:?}, F {factor}"
        );
    }
}

/// The time points of a transient of `netlist` and the voltage of `node` at
/// each.
fn waveform(netlist: &Netlist, node: &str, stop: f64, step: f64) -> (Vec<f64>, Vec<f64>) {
    let run = engine()
        .run_tran(netlist, stop, step)
        .expect("the transient runs");
    let index = run
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no node {node} in {:?}", run.node_names));
    (run.time.clone(), run.voltages[index].clone())
}

/// `values` at `time`, linearly between the points of `times`.
fn at(times: &[f64], values: &[f64], time: f64) -> f64 {
    let after = times
        .partition_point(|&t| t < time)
        .clamp(1, times.len() - 1);
    let (t0, t1) = (times[after - 1], times[after]);
    let share = if t1 > t0 {
        (time - t0) / (t1 - t0)
    } else {
        0.0
    };
    values[after - 1] + share * (values[after] - values[after - 1])
}

/// The line's transmission is a delay and nothing else, so the block's
/// rational model is a constant behind a delay line, and its transient is
/// the line's.
#[test]
fn a_transient_through_the_block_of_a_line_is_the_lines() {
    let file = DataFile::new("nport-tran-line.s2p", &long_line_file());
    let deck = |network: &str| {
        Netlist::parse(&format!(
            "line\nV1 src 0 PULSE(0 1 1n 0.5n 0.5n 3n 40n)\nRs src p1 50\n{network}\
             RL p2 0 50\n.end\n"
        ))
        .expect("deck parses")
    };
    let line = deck("T1 p1 0 p2 0 Z0=50 TD=100n\n");
    let block = deck(&format!(
        "S1 p1 p2 0 line\n.model line S TSTONEFILE={}\n",
        file.0
    ));
    let (times, want) = waveform(&line, "p2", 120e-9, 0.05e-9);
    let (block_times, got) = waveform(&block, "p2", 120e-9, 0.05e-9);
    for (&time, &want) in times.iter().zip(&want) {
        let got = at(&block_times, &got, time);
        assert!(
            (got - want).abs() < 1e-6,
            "v(p2) at {time:e} s: block {got}, line {want}"
        );
    }
}

/// A cable of 55 Ω and `delay` seconds whose loss grows with the root of the
/// frequency, as a conductor's does, and with the frequency, as an
/// insulator's.
fn lossy_cable(delay: f64, f: f64) -> [Complex64; 4] {
    let ghz = c(0.0, f / 1e9);
    let turn = c(0.0, std::f64::consts::TAU * f * delay);
    let line = turn + ghz.sqrt() * 0.1 + 0.03 * f / 1e9;
    let (sh, ch) = (line.sinh(), line.cosh());
    from_chain(ch, sh * 55.0, sh / 55.0, ch)
}

fn lossy_cable_file(name: &str, delay: f64) -> DataFile {
    let frequencies: Vec<f64> = (0..=200).map(|k| f64::from(k) * 1e7).collect();
    let cable = |f| lossy_cable(delay, f);
    DataFile::new(name, &touchstone(&frequencies, cable, ""))
}

/// Between ends of the file's own 50 Ω a source of `Vs` puts `S21·Vs/2` at the
/// far end, whatever the cable's impedance. A pulse with edges of 4 ns has
/// little above the file's 2 GHz. Once it has passed, some of the block's
/// unknowns hold only the roundings of the waves beside them, and the run goes
/// on.
#[test]
fn a_pulse_through_the_block_of_a_lossy_cable_arrives_as_the_cable_passes_it() {
    const EDGE: f64 = 4e-9;
    let file = lossy_cable_file("nport-lossy-cable.s2p", 10e-9);
    let netlist = Netlist::parse(&format!(
        "cable\nV1 src 0 PULSE(0 1 1n {EDGE} {EDGE} 10n)\nR1 src p1 50\nR2 p2 0 50\n\
         S1 p1 p2 0 cable\n.model cable S TSTONEFILE={}\n.end\n",
        file.0
    ))
    .expect("deck parses");
    let (times, far) = waveform(&netlist, "p2", 100e-9, 0.1e-9);
    // The same pulse every half microsecond, long after the last one's
    // echoes, as a sum of harmonics up to 20 GHz.
    const PERIOD: f64 = 0.5e-6;
    const WIDTH: f64 = 10e-9 + EDGE;
    let middle = 1e-9 + (EDGE + WIDTH) / 2.0;
    // What enters the cable at each harmonic, and what leaves it.
    let harmonics: Vec<(f64, f64, Complex64)> = (1..10_000)
        .map(|k| {
            let f = f64::from(k) / PERIOD;
            let sine = |t: f64| (std::f64::consts::PI * f * t).sin();
            let edge = sine(EDGE) / (std::f64::consts::PI * f * EDGE);
            let entering = edge * sine(WIDTH) / (std::f64::consts::PI * f) / PERIOD;
            (f, entering, lossy_cable(10e-9, f)[2] * entering)
        })
        .collect();
    // The fit follows the file within 1 %. Above the file's last frequency
    // all that is known of it is that it passes no more than comes in.
    let allowed: f64 = harmonics
        .iter()
        .map(|(f, entering, leaving)| {
            if *f <= 2e9 {
                0.01 * entering.abs()
            } else {
                entering.abs() + leaving.norm()
            }
        })
        .sum();
    let mut worst = 0.0_f64;
    for (&time, &got) in times.iter().zip(&far) {
        let turn = c(0.0, std::f64::consts::TAU * (time - middle) / PERIOD).exp();
        let mut turned = c(1.0, 0.0);
        let mut sum = 0.0;
        for (_, _, leaving) in &harmonics {
            turned *= turn;
            sum += (leaving * turned).re;
        }
        worst = worst.max((got - 0.5 * WIDTH / PERIOD - sum).abs());
    }
    assert!(
        worst < allowed,
        "{worst} V from the cable's own answer, past {allowed}"
    );
}

/// Edges far faster than the file reaches, into every kind of end: each run
/// comes to its last point, at the voltage a wire would have there. The bound
/// is the fit's 1 %, of the 1 V source.
#[test]
fn a_fast_pulse_through_the_block_of_a_lossy_cable_settles_at_any_end() {
    let file = lossy_cable_file("nport-lossy-cable-ends.s2p", 10e-9);
    for (end, settled) in [("R2 p2 0 50\n", 0.5), ("", 1.0), ("R2 p2 0 1u\n", 0.0)] {
        for edge in ["100p", "10p"] {
            let netlist = Netlist::parse(&format!(
                "cable\nV1 src 0 PULSE(0 1 1n {edge})\nR1 src p1 50\n{end}\
                 S1 p1 p2 0 cable\n.model cable S TSTONEFILE={}\n.end\n",
                file.0
            ))
            .expect("deck parses");
            let (times, far) = waveform(&netlist, "p2", 100e-9, 0.1e-9);
            assert_eq!(times.last(), Some(&100e-9));
            let last = far[far.len() - 1];
            assert!(
                (last - settled).abs() < 0.01,
                "{end}edge {edge}: {last} V, not {settled}"
            );
        }
    }
}

/// What a mode of two coupled lines scatters: `z0` Ω and `delay` seconds,
/// with a loss of its own.
fn mode(z0: f64, delay: f64, f: f64) -> [Complex64; 4] {
    let ghz = c(0.0, f / 1e9);
    let line = c(0.0, std::f64::consts::TAU * f * delay) + ghz.sqrt() * 0.004;
    let (sh, ch) = (line.sinh(), line.cosh());
    from_chain(ch, sh * z0, sh / z0, ch)
}

/// Driven alike, two coupled lines are their even mode.
fn even_mode(f: f64) -> [Complex64; 4] {
    mode(60.0, 66e-12, f)
}

/// The file of two coupled lines, ports 1 and 2 at the ends of one and ports
/// 3 and 4 at those of the other: half the sum of its even and its odd mode
/// within a line, and half their difference across.
fn pair_file(name: &str) -> DataFile {
    let mut text = String::from("# Hz S RI R 50\n");
    for f in (0..=100).map(|k| f64::from(k) * 1e8) {
        let (even, odd) = (even_mode(f), mode(42.0, 58e-12, f));
        text += &format!("{f:e}");
        for (to, from) in (0..4).flat_map(|to| (0..4).map(move |from| (to, from))) {
            let entry = 2 * (to % 2) + from % 2;
            let side = if to / 2 == from / 2 { 1.0 } else { -1.0 };
            let s = (even[entry] + odd[entry] * side) / 2.0;
            text += &format!(" {:.17e} {:.17e}", s.re, s.im);
        }
        text.push('\n');
    }
    DataFile::new(name, &text)
}

/// Two lines driven alike: the odd mode carries nothing but roundings of the
/// even one, at every step of a transient and of a shooting orbit. Both
/// settle to the even mode's own answer, and to each other.
#[test]
fn a_pair_driven_alike_settles_to_its_even_mode() {
    const FREQUENCY: f64 = 4e9;
    const PERIOD: f64 = 1.0 / FREQUENCY;
    let file = pair_file("nport-pair-alike.s4p");
    let netlist = Netlist::parse(&format!(
        "alike\nV1 src 0 SIN(0 2 {FREQUENCY})\nR1 src a 50\nR2 b 0 50\nR3 src d 50\nR4 e 0 50\n\
         S1 a b d e 0 pair\n.model pair S TSTONEFILE={}\n.end\n",
        file.0
    ))
    .expect("deck parses");
    let config = rspice_core::analysis::PssConfig::new(FREQUENCY).with_tstab_periods(4);
    let pss = engine()
        .run_pss(&netlist, config)
        .expect("PSS converges")
        .result;
    let orbit = |node: &str| {
        let index = pss
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(node))
            .expect("the node is there");
        &pss.waveforms[index].values
    };
    let settled = |node| waveform(&netlist, node, 12.0 * PERIOD, PERIOD / 200.0);
    let ((times, far), (_, other)) = (settled("b"), settled("e"));

    // Roundings of a volt, however often they are passed on.
    let apart = |one: &[f64], two: &[f64]| {
        let apart = one.iter().zip(two).map(|(one, two)| (one - two).abs());
        apart.fold(0.0, f64::max)
    };
    assert!(apart(&far, &other) < 1e-9);
    assert!(apart(orbit("b"), orbit("e")) < 1e-9);

    // The trapezoidal rule turns a wave by (ωh)²/12 of its phase too little,
    // and between two points a sine is off by (ωh)²/8.
    let phase = std::f64::consts::TAU * FREQUENCY * 66e-12;
    let step_error = |step: f64| {
        let turn = std::f64::consts::TAU * FREQUENCY * step;
        turn * turn * (phase / 12.0 + 1.0 / 8.0)
    };
    let longest = |times: &[f64]| {
        let steps = times.windows(2).map(|pair| pair[1] - pair[0]);
        steps.fold(0.0, f64::max)
    };
    let steps = step_error(longest(&pss.time)) + step_error(longest(&times));
    let passed = even_mode(FREQUENCY)[2];
    let (mut from_line, mut from_transient) = (0.0_f64, 0.0_f64);
    for (&time, &got) in pss.time.iter().zip(orbit("b")) {
        let time = time - pss.time[0];
        let turn = c(0.0, std::f64::consts::TAU * FREQUENCY * time).exp();
        from_line = from_line.max((got - (passed * turn).im).abs());
        from_transient = from_transient.max((got - at(&times, &far, 11.0 * PERIOD + time)).abs());
    }
    assert!(from_transient < steps, "{from_transient} V, past {steps}");
    // The fit follows the file within 1 %.
    assert!(from_line < 0.01 + steps, "{from_line} V");
}

/// What two cables of different lengths pass on arrives after two delays.
/// A sine has no corners, and its arrivals ask for no steps of their own,
/// whatever the steps they were launched with.
#[test]
fn a_sine_through_two_cables_takes_the_steps_it_is_given() {
    let files = [
        lossy_cable_file("nport-longer-cable.s2p", 10e-9),
        lossy_cable_file("nport-shorter-cable.s2p", 8.3e-9),
    ];
    let netlist = Netlist::parse(&format!(
        "cables\nV1 src 0 SIN(0 2 0.5g)\nR1 src p1 50\nR2 p2 0 50\nS1 p1 p2 0 longer\n\
         S2 p1 p2 0 shorter\n.model longer S TSTONEFILE={}\n\
         .model shorter S TSTONEFILE={}\n.end\n",
        files[0].0, files[1].0
    ))
    .expect("deck parses");
    const PERIOD: f64 = 2e-9;
    let (times, _) = waveform(&netlist, "p2", 40.0 * PERIOD, PERIOD / 100.0);
    let settled = times.len() - times.partition_point(|&time| time < 30.0 * PERIOD);
    // Landing on each arrival took twice the steps.
    assert!(settled < 1_500, "{settled} steps in ten periods of 100");
}

/// A source whose gain on itself reaches 1 leaves its node without an
/// equation. A block in the same circuit does not hide that, neither from a
/// transient nor from shooting.
#[test]
fn a_singular_circuit_with_a_block_is_refused() {
    let file = DataFile::new("nport-singular.s2p", &touchstone(&megahertz(200), pad, ""));
    let block = format!("S1 p1 p2 0 pad\n.model pad S TSTONEFILE={}\n", file.0);
    for between in [block.as_str(), PAD] {
        let netlist = Netlist::parse(&format!(
            "singular\nV1 src 0 SIN(0 1 100meg)\nRS src p1 50\nRL p2 0 50\n{between}\
             B1 x 0 V=v(x)*min(1,time/5n)\nRX x 0 1k\n.end\n"
        ))
        .expect("deck parses");
        let refused = engine()
            .run_tran(&netlist, 20e-9, 50e-12)
            .expect_err("from 5 ns on nothing says what v(x) is");
        assert!(
            refused.to_string().starts_with("Convergence failed"),
            "{between}: {refused}"
        );

        let netlist = Netlist::parse(&format!(
            "singular in part of each period\nV1 src 0 SIN(0 1 100meg)\nRS src p1 50\n\
             RL p2 0 50\n{between}B1 x 0 V=v(x)*min(1,2*abs(v(src)))\nRX x 0 1k\n.end\n"
        ))
        .expect("deck parses");
        let refused = engine()
            .run_pss(
                &netlist,
                rspice_core::analysis::PssConfig::new(100e6).with_tstab_periods(1),
            )
            .map(|_| ())
            .expect_err("while v(src) is past 0.5 V nothing says what v(x) is");
        assert!(
            refused.to_string().starts_with("Convergence failed"),
            "{between}: {refused}"
        );
    }
}

/// A cable of 10 ns between two connectors, each an inductor in series and a
/// capacitor to ground. Its waves reflect at both ends, and each port's echoes
/// arrive 20 ns apart. What it loses is an ohm at each end of the line.
fn long_cable(f: f64) -> [Complex64; 4] {
    let s = c(0.0, std::f64::consts::TAU * f);
    let turn = std::f64::consts::TAU * f * 10e-9;
    let one = c(1.0, 0.0);
    let near = [
        one + s * s * (0.5e-9 * 0.3e-12),
        s * 0.5e-9,
        s * 0.3e-12,
        one,
    ];
    let line = [
        c(turn.cos(), 0.0),
        c(0.0, 55.0 * turn.sin()),
        c(0.0, turn.sin() / 55.0),
        c(turn.cos(), 0.0),
    ];
    let ohm = [one, one, c(0.0, 0.0), one];
    let far = [
        one,
        s * 0.6e-9,
        s * 0.2e-12,
        one + s * s * (0.6e-9 * 0.2e-12),
    ];
    let cascade = |p: [Complex64; 4], q: [Complex64; 4]| {
        [
            p[0] * q[0] + p[1] * q[2],
            p[0] * q[1] + p[1] * q[3],
            p[2] * q[0] + p[3] * q[2],
            p[2] * q[1] + p[3] * q[3],
        ]
    };
    let line = cascade(cascade(ohm, line), ohm);
    let [a, b, cc, d] = cascade(cascade(near, line), far);
    from_chain(a, b, cc, d)
}

/// The block of a long cable's file sends a pulse back and forth as the cable
/// itself does: every echo arrives when it should and as high as it should.
/// A few poles behind each arrival's own delay follow it, where one delay to
/// an entry would need a pole for nearly every ripple of the file.
#[test]
fn a_transient_through_the_block_of_a_long_cable_has_every_echo() {
    let frequencies: Vec<f64> = (0..=800).map(|k| k as f64 * 5e6).collect();
    let file = DataFile::new(
        "nport-long-cable.s2p",
        &touchstone(&frequencies, long_cable, ""),
    );
    // Neither the source nor the load is matched, so the pulse keeps
    // reflecting.
    let deck = |network: &str| {
        Netlist::parse(&format!(
            "cable\nV1 src 0 PULSE(0 1 1n 0.5n 0.5n 3n 1u)\nRs src p1 20\n{network}\
             RL p2 0 150\n.end\n"
        ))
        .expect("deck parses")
    };
    let cable = deck(
        "L1 p1 a 0.5n\nC1 a 0 0.3p\nR1 a b 1\nT1 b 0 c 0 Z0=55 TD=10n\nR2 c d 1\n\
         C2 d 0 0.2p\nL2 d p2 0.6n\n",
    );
    let block = deck(&format!(
        "S1 p1 p2 0 cable\n.model cable S TSTONEFILE={}\n",
        file.0
    ));
    // Each pass through the block is within 1 % of the wave, the fit
    // tolerance. A wave comes back from the source by 30/70 and from the load
    // by 1/2 of itself, and what those keep adding up to is 1/(1 - 3/14).
    let share = 0.01 * 2.0 / (1.0 - 3.0 / 14.0);
    for (node, echo) in [("p1", 41.0e-9), ("p2", 51.0e-9)] {
        let (times, want) = waveform(&cable, node, 70e-9, 0.05e-9);
        let (block_times, got) = waveform(&block, node, 70e-9, 0.05e-9);
        for (&time, &want) in times.iter().zip(&want) {
            let got = at(&block_times, &got, time);
            assert!(
                (got - want).abs() < share,
                "v({node}) at {time:e} s: block {got}, cable {want}"
            );
        }
        // A block without the second echo would be further off than that.
        assert!(at(&times, &want, echo + 2e-9).abs() > share, "{node}");
    }
}

/// The operating point of a transient, which the block's rational model
/// gives, is the one `.op` takes from its file.
#[test]
fn the_transient_starts_where_the_operating_point_is() {
    let file = DataFile::new("nport-tran-op.s2p", &touchstone(&megahertz(100), pad, ""));
    let netlist = driven(&format!(
        "S1 p1 p2 0 pad\n.model pad S TSTONEFILE={}\n",
        file.0
    ));
    let op = engine().run_dc_op(&netlist).expect(".OP runs");
    let (_, values) = waveform(&netlist, "p2", 10e-9, 1e-9);
    let want = op.try_voltage_named("p2").expect("p2 has a voltage");
    assert!(
        (values[0] - want).abs() < 1e-12 * want.abs().max(1.0),
        "transient starts at {}, .op gives {want}",
        values[0]
    );
}

/// With acmodel=timedomain an S-parameter analysis reads the model the
/// transient runs, which is within the fit's tolerance of the file at the
/// file's own frequencies.
#[test]
fn the_time_domain_model_in_ac_is_within_the_fit_tolerance() {
    let frequencies: Vec<f64> = (0..=100).map(|k| k as f64 * 10e6).collect();
    let file = DataFile::new("nport-acmodel-pad.s2p", &touchstone(&frequencies, pad, ""));
    let (relerr, abserr) = (1e-4, 1e-6);
    let deck = format!(
        "time-domain model\nS1 p1 p2 0 pad acmodel=timedomain relerr={relerr} abserr={abserr}\n\
         .model pad S TSTONEFILE={}\n.SP LIN 100 10meg 1g PORT1=(p1) PORT2=(p2)\n.end\n",
        file.0
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let run = engine()
        .run_sp_with_abort(&netlist, &sp_card(&netlist), &NoAbort)
        .expect(".SP runs");
    for matrix in &run.scattering.data {
        let file = pad(matrix.frequency);
        for (index, (row, column)) in [(1, 1), (1, 2), (2, 1), (2, 2)].into_iter().enumerate() {
            let got = matrix.get(row, column);
            let tolerance = relerr * file[index].norm() + abserr;
            assert!(
                (got - file[index]).norm() <= tolerance * (1.0 + 1e-9),
                "S{row}{column} at {:e} Hz: model {got}, file {}",
                matrix.frequency,
                file[index]
            );
        }
    }
}

/// A third-order Butterworth low-pass of 3 MHz between 50 Ω ports: shunt
/// C, series L, shunt C.
const BUTTERWORTH: &str = "C1 a 0 1.0610330e-9\nL1 a b 5.3051648e-6\nC2 b 0 1.0610330e-9\n";

fn butterworth(f: f64) -> [Complex64; 4] {
    let [a, b, cc, d] = butterworth_chain(f);
    from_chain(a, b, cc, d)
}

/// The low-pass's chain matrix `[A, B, C, D]`.
fn butterworth_chain(f: f64) -> [Complex64; 4] {
    let w = std::f64::consts::TAU * f;
    let (one, zero) = (c(1.0, 0.0), c(0.0, 0.0));
    let shunt = |y: Complex64| [one, zero, y, one];
    let series = |z: Complex64| [one, z, zero, one];
    let product = |p: [Complex64; 4], q: [Complex64; 4]| {
        [
            p[0] * q[0] + p[1] * q[2],
            p[0] * q[1] + p[1] * q[3],
            p[2] * q[0] + p[3] * q[2],
            p[2] * q[1] + p[3] * q[3],
        ]
    };
    product(
        product(
            shunt(c(0.0, w * 1.0610330e-9)),
            series(c(0.0, w * 5.3051648e-6)),
        ),
        shunt(c(0.0, w * 1.0610330e-9)),
    )
}

/// The steady state of a clipped sine through the block of a low-pass is
/// the one through the low-pass itself. The file is a third-order network
/// sampled from DC, so its rational model is exact to the fit tolerance
/// asked of it, 1e-6; both orbits integrate at a relative tolerance of 1e-6,
/// and the bound allows that tolerance a hundredfold for its accumulation
/// over the settling periods.
#[test]
fn a_steady_state_through_the_block_of_a_filter_is_the_filters() {
    let frequencies: Vec<f64> = (0..=200).map(|k| k as f64 * 0.5e6).collect();
    let file = DataFile::new(
        "nport-pss-filter.s2p",
        &touchstone(&frequencies, butterworth, ""),
    );
    let deck = |network: &str| {
        Netlist::parse(&format!(
            "clipped sine\nV1 in 0 SIN(0 2 1meg)\nRs in a 50\nD1 a 0 dclip\nD2 0 a dclip\n\
             {network}RL b 0 50\n.model dclip D IS=1e-14 N=1\n.options reltol=1e-6\n.end\n"
        ))
        .expect("deck parses")
    };
    let lumped = deck(BUTTERWORTH);
    let block = deck(&format!(
        "S1 a b 0 filter relerr=1e-6 abserr=1e-9\n.model filter S TSTONEFILE={}\n",
        file.0
    ));
    let config = || {
        rspice_core::analysis::PssConfig::new(1e6)
            .with_tstab_periods(20)
            .with_tolerance(1e-9)
    };
    let orbit = |netlist: &Netlist| {
        let result = engine().run_pss(netlist, config()).expect("PSS converges");
        let pss = result.result;
        let index = pss
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("b"))
            .expect("node b");
        (pss.time.clone(), pss.waveforms[index].values.clone())
    };
    let (times, want) = orbit(&lumped);
    let (block_times, got) = orbit(&block);
    let amplitude = want.iter().fold(0.0_f64, |peak, v| peak.max(v.abs()));
    assert!(
        amplitude > 0.1,
        "the filter passes the fundamental: {amplitude}"
    );
    for (&time, &want) in times.iter().zip(&want) {
        let got = at(&block_times, &got, time);
        assert!(
            (got - want).abs() < 1e-4 * amplitude,
            "v(b) at {time:e} s: block {got}, filter {want}"
        );
    }
}
/// Pole-zero analysis runs the block's rational model. Through terminations
/// other than the file's 50 Ω, which make every entry of the file count, the
/// poles, zeros and DC gain it finds give back the transfer of the low-pass
/// the file was taken from at every point of the file, within what the fit's
/// tolerance allows that transfer: each entry's tolerance times the
/// transfer's sensitivity to that entry, to first order, and a hundredth
/// more for the second-order term, which is smaller by the tolerance times
/// |Γ|·|N|, under 1e-4 here.
#[test]
fn pole_zero_through_the_block_of_a_filter_gives_the_filters_transfer() {
    let frequencies: Vec<f64> = (0..=200).map(|k| k as f64 * 0.5e6).collect();
    let file = DataFile::new(
        "nport-pz-filter.s2p",
        &touchstone(&frequencies, butterworth, ""),
    );
    let (relerr, abserr) = (1e-4, 1e-6);
    let (source, load) = (25.0, 100.0);
    let netlist = Netlist::parse(&format!(
        "pole-zero\nV1 in 0 AC 1\nRs in a {source}\n\
         S1 a b 0 filter relerr={relerr} abserr={abserr}\n.model filter S TSTONEFILE={}\n\
         RL b 0 {load}\n.pz in 0 b 0 vol pz\n.end\n",
        file.0
    ))
    .expect("deck parses");
    let pz = engine()
        .run_pz_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
        .expect(".PZ runs");
    let gain = pz.dc_gain.expect("the transfer has a DC value");
    let z0 = 50.0_f64;
    let reflection = |r: f64| (r - z0) / (r + z0);
    let (gs, gl) = (reflection(source), reflection(load));
    for &f in &frequencies {
        let s = c(0.0, std::f64::consts::TAU * f);
        let got = pz.zeros.iter().fold(c(gain, 0.0), |h, z| h * (1.0 - s / z))
            / pz.poles.iter().fold(c(1.0, 0.0), |h, p| h * (1.0 - s / p));
        let [a, b, cc, d] = butterworth_chain(f);
        let want = load / (a * load + b + cc * source * load + d * source);
        // The file's waves for a unit source: reflected b = N·S·e and
        // incident a = Γ·b + e, with N = (I − S·Γ)⁻¹ and e = (√50/(Rs + 50),
        // 0); V(b) = √50·(1 + Γ_L)·b₂. A change δS moves b by N·δS·a.
        let file = butterworth(f);
        let [s11, s12, s21, s22] = file;
        let e1 = z0.sqrt() / (source + z0);
        let det = (1.0 - s11 * gs) * (1.0 - s22 * gl) - s12 * gl * s21 * gs;
        let row = [s21 * gs / det, (1.0 - s11 * gs) / det];
        let reflected = [
            ((1.0 - s22 * gl) * s11 + s12 * gl * s21) * e1 / det,
            s21 * e1 / det,
        ];
        let incident = [gs * reflected[0] + e1, gl * reflected[1]];
        let mut bound = 0.0;
        for (index, entry) in file.iter().enumerate() {
            let (i, j) = (index / 2, index % 2);
            bound += row[i].norm() * incident[j].norm() * (relerr * entry.norm() + abserr);
        }
        bound *= z0.sqrt() * (1.0 + gl) * 1.01;
        assert!(
            (got - want).norm() <= bound,
            "V(b)/V(in) at {f:e} Hz: poles and zeros give {got}, the filter {want}, \
             bound {bound:e}"
        );
    }
}

/// The output filter of a buck converter, 22 µH then 22 µF, with 20 mΩ in
/// series with each.
fn buck_filter(f: f64) -> [Complex64; 4] {
    let w = std::f64::consts::TAU * f;
    let z = c(0.02, w * 22e-6);
    let y = c(0.0, w * 22e-6) / (1.0 + c(0.0, w * 22e-6) * 0.02);
    from_chain(1.0 + z * y, z, y, c(1.0, 0.0))
}

/// A closed-loop buck converter, 12 V to 5 V into 2 Ω at 100 kHz, with its
/// output filter given by `filter` between `sw` and `out`.
fn closed_loop_buck(filter: &str) -> Netlist {
    Netlist::parse(&format!(
        "closed-loop buck\nVin in 0 12\nVramp ramp 0 PULSE(0 1 0 9.99u 10n 0 10u)\n\
         Vref ref 0 PWL(0 0 200u 2.5)\nVprobe out outp 0\nRf1 outp fb 10k\nRf2 fb 0 10k\n\
         G1 0 comp ref fb 0.1m\nCcomp comp 0 100n\nRo comp 0 10Meg\nS1 in sw comp ramp swm\n\
         D1 0 sw dfw\n{filter}Rload out 0 2\nRsn sw z 100\nCsn z 0 1n\n\
         .model swm SW(Ron=20m Roff=1Meg Vt=0 Vh=1m)\n.model dfw D(Is=1e-6 N=1.05 Rs=10m)\n\
         .options reltol=1e-3\n.end\n"
    ))
    .expect("the buck parses")
}

/// The file of the buck's filter: DC, then 10 Hz to 1 GHz at 20 points a
/// decade.
fn buck_filter_file(name: &str) -> DataFile {
    let frequencies: Vec<f64> = std::iter::once(0.0)
        .chain((0..=160).map(|k| 10f64.powf(1.0 + f64::from(k) / 20.0)))
        .collect();
    DataFile::new(name, &touchstone(&frequencies, buck_filter, ""))
}

/// The answers of the periodic small-signal analyses on a converter's
/// switch-event orbit: PAC's line transfer to V(out) at 1 kHz and 40 kHz,
/// STB's loop gain at the probe, and PNOISE's output noise at 1 kHz and
/// 10 kHz.
struct SwitchedSmallSignal {
    line: Vec<Complex64>,
    loop_frequencies: Vec<f64>,
    loop_gains: Vec<Complex64>,
    noise: Vec<f64>,
}

fn switched_small_signal(netlist: &Netlist) -> SwitchedSmallSignal {
    use rspice_core::analysis::stb::{StbConfig, StbSweepType};
    use rspice_core::analysis::{PacConfig, PacSweepType, PssConfig};
    let engine = engine();
    let point = engine
        .run_pss_operating_point_with_abort(
            netlist,
            PssConfig::new(100.0e3).with_tstab(300.0e-6),
            &NoAbort,
        )
        .expect("the converter's orbit certifies");
    let pac = engine
        .run_pac_from_pss_with_abort(
            netlist,
            PacConfig::new()
                .with_sweep(1.0e3, 40.0e3, 2)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(0, 0)
                .with_input_source("Vin")
                .with_output_node("out"),
            &point,
            &NoAbort,
        )
        .expect("PAC runs on the converter's orbit");
    let out = pac.result.node_index("out").expect("v(out) is solved");
    let line = (0..2)
        .map(|index| {
            pac.result
                .get_sideband_data(index, 0)
                .expect("sideband 0 is published")
                .node_voltages[out]
        })
        .collect();
    let mut config = StbConfig::new()
        .with_sweep(625.0, 40.0e3, 2)
        .with_sweep_type(StbSweepType::Octave)
        .with_probe("Vprobe");
    config.carrier = rspice_core::netlist::StbCarrier::Shooting;
    let stb = engine
        .run_stb_from_pss_with_abort(netlist, config, &point, &NoAbort)
        .expect("STB runs on the converter's orbit");
    let noise = engine
        .run_pnoise_from_pss_with_abort(
            netlist,
            &[1.0e3, 10.0e3],
            "out",
            None,
            None,
            7,
            &point,
            &NoAbort,
        )
        .expect("PNOISE runs on the converter's orbit");
    SwitchedSmallSignal {
        line,
        loop_frequencies: stb.frequencies.clone(),
        loop_gains: stb.loop_gains.clone(),
        noise: noise.output_noise.clone(),
    }
}

/// PAC, STB and PNOISE on a converter's switch-event orbit run the block's
/// rational model where its output filter stands, and answer as the filter
/// does. The block's file is the filter's, a second-order network its model
/// meets to 1e-6; each run certifies its answer to the decks' relative
/// tolerance, 1e-3, so the two transfers may differ by twice that, the loop
/// gains, each a ratio of two such answers, by four times, and the noise
/// powers, squares of such answers, by four times. The filter's 20 mΩ are
/// quiet on both sides, its noise being the block's own.
#[test]
fn switch_event_small_signal_through_the_block_of_a_filter_is_the_filters() {
    let file = buck_filter_file("nport-buck-filter.s2p");
    let lumped = switched_small_signal(&closed_loop_buck(
        "L1 sw x 22u\nRL x out 20m noisy=0\nC1 out y 22u\nRESR y 0 20m noisy=0\n",
    ));
    let block = switched_small_signal(&closed_loop_buck(&format!(
        "Sfilter sw out 0 filter relerr=1e-6 abserr=1e-9 isnoisy=no\n\
         .model filter S TSTONEFILE={}\n",
        file.0
    )));
    let reltol = 1e-3;
    for (index, (got, want)) in block.line.iter().zip(&lumped.line).enumerate() {
        eprintln!("line transfer {index}: block {got}, filter {want}");
        assert!(
            (got - want).norm() <= 2.0 * reltol * want.norm(),
            "line transfer {index}: block {got}, filter {want}"
        );
    }
    assert_eq!(block.loop_frequencies, lumped.loop_frequencies);
    for ((frequency, got), want) in block
        .loop_frequencies
        .iter()
        .zip(&block.loop_gains)
        .zip(&lumped.loop_gains)
    {
        eprintln!("loop gain at {frequency} Hz: block {got}, filter {want}");
        assert!(
            (got - want).norm() <= 4.0 * reltol * want.norm(),
            "loop gain at {frequency} Hz: block {got}, filter {want}"
        );
    }
    for (index, (got, want)) in block.noise.iter().zip(&lumped.noise).enumerate() {
        eprintln!("output noise {index}: block {got:e}, filter {want:e}");
        assert!(
            (got - want).abs() <= 4.0 * reltol * want,
            "output noise {index}: block {got:e}, filter {want:e}"
        );
    }
}

/// PNOISE on a switch-event orbit adds white, independent sources only, so
/// a block whose noise is on, which depends on frequency and is correlated
/// across its ports, is refused by name rather than left out.
#[test]
fn switch_event_pnoise_refuses_a_noisy_block_by_name() {
    use rspice_core::analysis::PssConfig;
    let file = buck_filter_file("nport-buck-filter-noisy.s2p");
    let netlist = closed_loop_buck(&format!(
        "Sfilter sw out 0 filter relerr=1e-6 abserr=1e-9\n.model filter S TSTONEFILE={}\n",
        file.0
    ));
    let engine = engine();
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(100.0e3).with_tstab(300.0e-6),
            &NoAbort,
        )
        .expect("the converter's orbit certifies");
    let error = engine
        .run_pnoise_from_pss_with_abort(&netlist, &[1.0e3], "out", None, None, 7, &point, &NoAbort)
        .expect_err("a noisy block is refused")
        .to_string();
    assert!(
        error.contains("N-port 'SFILTER'") || error.contains("N-port 'Sfilter'"),
        "{error}"
    );
    assert!(error.contains("isnoisy=no"), "{error}");
}

/// What the small-signal analyses answer at `out` on the shooting orbit of a
/// 1 MHz clipped sine, at offsets of 0.5 and 1.5 MHz.
struct OrbitSmallSignal {
    /// PAC's transfers from V1 to sidebands -2 to 2, offset by offset.
    transfers: Vec<Complex64>,
    /// PXF's transfers from V1 at sideband 1 to sideband -1.
    paths: Vec<Complex64>,
    /// PSTB's return ratios at Vprobe.
    loop_gains: Vec<Complex64>,
    /// PNOISE's output noise at 0.5 MHz.
    noise: f64,
}

/// Two clipping diodes ahead of `network`, which stands between p1 and p2
/// and mixes the input onto the other sidebands, and a 50 Ω load behind a
/// probe.
fn clipped(network: &str) -> Netlist {
    Netlist::parse(&format!(
        "clipped sine\nV1 in 0 SIN(0 2 1meg) AC 1\nRs in p1 50\nD1 p1 0 dclip\n\
         D2 0 p1 dclip\n{network}Vprobe p2 out 0\nRL out 0 50\n\
         .model dclip D IS=1e-14 N=1\n.options reltol=1e-6\n.end\n"
    ))
    .expect("deck parses")
}

/// The 1 MHz orbit of `netlist`, shot to a period map residual of 1e-9.
fn orbit(netlist: &Netlist) -> PssOperatingPoint {
    engine()
        .run_pss_operating_point_with_abort(
            netlist,
            rspice_core::analysis::PssConfig::new(1e6)
                .with_tstab_periods(20)
                .with_tolerance(1e-9),
            &NoAbort,
        )
        .expect("the orbit certifies")
}

/// PAC's transfers from V1 to `out` on `orbit`, at sidebands -2 to 2 of
/// 0.5 MHz and then of 1.5 MHz.
fn orbit_transfers(netlist: &Netlist, orbit: &PssOperatingPoint) -> Vec<Complex64> {
    use rspice_core::analysis::{PacConfig, PacSweepType};
    let pac = engine()
        .run_pac_from_pss_with_abort(
            netlist,
            PacConfig::new()
                .with_sweep(0.5e6, 1.5e6, 2)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(-2, 2)
                .with_input_source("V1")
                .with_output_node("out"),
            orbit,
            &NoAbort,
        )
        .expect("PAC runs on the orbit");
    let out = pac.result.node_index("out").expect("v(out) is solved");
    (0..2)
        .flat_map(|index| (-2..=2).map(move |sideband| (index, sideband)))
        .map(|(index, sideband)| {
            pac.result
                .get_sideband_data(index, sideband)
                .expect("the sideband is published")
                .node_voltages[out]
        })
        .collect()
}

fn orbit_small_signal(netlist: &Netlist) -> OrbitSmallSignal {
    use rspice_core::netlist::{
        FreqVariation, PeriodicSourceSelector, PeriodicSweep, PstbCard, PxfCard, StbLoopGain,
    };
    let engine = engine();
    let point = orbit(netlist);
    let transfers = orbit_transfers(netlist, &point);
    let sweep = || PeriodicSweep {
        variation: FreqVariation::Lin,
        points: 2,
        start_freq: 0.5e6,
        stop_freq: 1.5e6,
    };
    let paths = engine
        .run_pxf_card_from_pss_with_abort(
            netlist,
            &PxfCard {
                sweep: sweep(),
                input_source: "V1".to_owned(),
                input_sideband: 1,
                output_node: "out".to_owned(),
                output_ref: None,
                output_sideband: -1,
                max_sideband: 2,
                reltol: Some(1e-6),
                abstol: Some(1e-12),
                source: PeriodicSourceSelector::Pss,
            },
            &point,
            &NoAbort,
        )
        .expect("PXF runs on the orbit")
        .points
        .iter()
        .map(|point| point.transfer)
        .collect();
    let loop_gains = engine
        .run_pstb_card_from_pss_with_abort(
            netlist,
            &PstbCard {
                sweep: sweep(),
                probe: "Vprobe".to_owned(),
                pair: None,
                compute_nyquist: false,
                loop_gain: StbLoopGain::ReturnRatio,
            },
            &point,
            &NoAbort,
        )
        .expect("PSTB runs on the orbit")
        .loop_gains
        .clone();
    let noise = engine
        .run_pnoise_from_pss_with_abort(netlist, &[0.5e6], "out", None, None, 3, &point, &NoAbort)
        .expect("PNOISE runs on the orbit")
        .output_noise[0];
    OrbitSmallSignal {
        transfers,
        paths,
        loop_gains,
        noise,
    }
}

/// Hold the block's answers to its network's, each to `share` of the largest
/// of its kind.
fn same_small_signal(label: &str, got: &OrbitSmallSignal, want: &OrbitSmallSignal, share: f64) {
    let largest = |values: &[Complex64]| values.iter().fold(0.0_f64, |m, v| m.max(v.norm()));
    let scale = largest(&want.transfers);
    let mixed = want
        .transfers
        .iter()
        .enumerate()
        .filter(|(index, _)| index % 5 != 2)
        .fold(0.0_f64, |m, (_, value)| m.max(value.norm()));
    assert!(
        mixed > 1e-3 * scale,
        "{label}: the diodes mix the input onto other sidebands: {mixed:e} against {scale:e}"
    );
    for (kind, got, want) in [
        ("PAC transfer", &got.transfers, &want.transfers),
        ("PXF transfer", &got.paths, &want.paths),
        ("PSTB return ratio", &got.loop_gains, &want.loop_gains),
    ] {
        assert_eq!(got.len(), want.len(), "{label}: {kind}");
        let scale = largest(want);
        for (index, (got, want)) in got.iter().zip(want).enumerate() {
            assert!(
                (got - want).norm() <= share * scale,
                "{label}: {kind} {index}: block {got}, network {want}"
            );
        }
    }
    assert!(
        (got.noise - want.noise).abs() <= 2.0 * share * want.noise,
        "{label}: output noise: block {:e}, network {:e}",
        got.noise,
        want.noise
    );
}

/// The small-signal analyses on a shooting orbit read the block's file at
/// every sideband, as on a harmonic-balance carrier. A resistive pad's file
/// is exact at every frequency, so the block's answers are the pad's to
/// rounding.
#[test]
fn periodic_small_signal_on_a_shooting_orbit_reads_the_file_at_every_sideband() {
    let file = DataFile::new(
        "nport-shooting-pi.s2p",
        &touchstone(&[1e6, 1e8], pi_pad, ""),
    );
    let want = orbit_small_signal(&clipped(PI_PAD));
    let got = orbit_small_signal(&clipped(&format!(
        "S1 p1 p2 0 pi\n.model pi S TSTONEFILE={}\n",
        file.0
    )));
    same_small_signal("pad", &got, &want, 1e-9);
}

/// The orbit of a block with states holds unknowns of its rational model
/// that the small-signal circuit, which reads the file, does not have; the
/// analyses leave exactly those out and answer as the network does. The file
/// gives the network at every frequency the analyses read, so what is left is
/// the orbit's own difference, a part in 10⁴ of the amplitude (see the steady
/// state above): on a diode's 0.7 V that moves its small-signal conductance,
/// and with it a transfer, by 0.07 mV over the thermal voltage, 26 mV, three
/// parts in a thousand.
///
/// The low-pass meets its ports with inductors, whose currents are smooth: a
/// port capacitor's jumps with the diodes, and an orbit that reports it takes
/// eight times the points.
#[test]
fn periodic_small_signal_on_a_shooting_orbit_leaves_out_the_blocks_own_states() {
    let low_pass = |f: f64| {
        let w = std::f64::consts::TAU * f;
        let (series, shunt) = (c(0.0, w * 2.6525825e-6), c(0.0, w * 2.1220659e-9));
        let a = 1.0 + series * shunt;
        from_chain(a, series * (1.0 + a), shunt, a)
    };
    let file = DataFile::new(
        "nport-shooting-filter.s2p",
        &touchstone(
            &(0..=200).map(|k| k as f64 * 0.5e6).collect::<Vec<_>>(),
            low_pass,
            "",
        ),
    );
    let want = orbit_small_signal(&clipped(
        "L1 p1 mid 2.6525825e-6\nC1 mid 0 2.1220659e-9\nL2 mid p2 2.6525825e-6\n",
    ));
    let got = orbit_small_signal(&clipped(&format!(
        "S1 p1 p2 0 net relerr=1e-6 abserr=1e-9\n.model net S TSTONEFILE={}\n",
        file.0
    )));
    same_small_signal("low-pass", &got, &want, 3e-3);
}

/// A block whose model keeps a delay adds its delayed waves to the orbit, and
/// they are left out too. The line's far end is matched, so the source sees
/// its 50 Ω and the load a copy of p1 that is 100 ns late: the reference is a
/// 50 Ω load and a buffer, each of its transfers turned by the delay at the
/// frequency it comes out at. The bound is the low-pass's.
#[test]
fn periodic_small_signal_on_a_shooting_orbit_leaves_out_the_blocks_own_delays() {
    let line = DataFile::new("nport-shooting-line.s2p", &long_line_file());
    let buffer = clipped("Rm p1 0 50\nE1 far 0 p1 0 2\nRo far p2 50\n");
    let block = clipped(&format!(
        "S1 p1 p2 0 net relerr=1e-6 abserr=1e-9\n.model net S TSTONEFILE={}\n",
        line.0
    ));
    let want = orbit_transfers(&buffer, &orbit(&buffer));
    let got = orbit_transfers(&block, &orbit(&block));
    let scale = want.iter().fold(0.0_f64, |m, v| m.max(v.norm()));
    let outputs = [0.5e6, 1.5e6]
        .into_iter()
        .flat_map(|offset| (-2..=2).map(move |sideband| offset + f64::from(sideband) * 1e6));
    for ((got, want), f) in got.iter().zip(&want).zip(outputs) {
        let want = want * Complex64::from_polar(1.0, -std::f64::consts::TAU * f * 100e-9);
        assert!(
            (got - want).norm() <= 3e-3 * scale,
            "PAC transfer to {f} Hz: block {got}, buffer {want}"
        );
    }
}

/// A file of a matched lossless line of 100 ns at 50 Ω, every 0.5 MHz from
/// DC to 500 MHz. Its transmission turns fifty times, more than a few poles
/// follow, so a time-domain model keeps the delay.
fn long_line_file() -> String {
    let frequencies: Vec<f64> = (0..=1000).map(|k| k as f64 * 0.5e6).collect();
    touchstone(
        &frequencies,
        |f| {
            let turn = Complex64::from_polar(1.0, -std::f64::consts::TAU * f * 100e-9);
            [c(0.0, 0.0), turn, turn, c(0.0, 0.0)]
        },
        "",
    )
}

/// A passive network's file that reads over 1 by less than the fit
/// tolerance, as measured files do, is a passive network's still: the block
/// has the network's thermal noise.
#[test]
fn a_file_a_little_over_one_keeps_its_thermal_noise() {
    let nearly = |f: f64| {
        if f > 5e8 {
            // Lossless but for a gain of 1.0005.
            [c(0.0, 0.0), c(1.0005, 0.0), c(1.0005, 0.0), c(0.0, 0.0)]
        } else {
            pi_pad(f)
        }
    };
    let file = DataFile::new(
        "nport-noise-nearly.s2p",
        &touchstone(&[1e6, 1e7, 1e8, 1e9], nearly, ""),
    );
    let lumped = output_noise(&driven(PI_PAD));
    let block = output_noise(&driven(&format!(
        "S1 p1 p2 0 pi\n.model pi S TSTONEFILE={}\n",
        file.0
    )));
    for (want, got) in lumped.iter().zip(&block) {
        assert!(
            (got - want).abs() < 1e-9 * want,
            "output noise: block {got} V²/Hz, network {want} V²/Hz"
        );
    }
}

/// `.op` and a transient's first point agree when the file's DC value reads
/// over 1 by less than the fit tolerance: both take it at 1.
#[test]
fn a_dc_value_a_little_over_one_is_one_value_everywhere() {
    let over = |_: f64| [c(0.0, 0.0), c(1.0005, 0.0), c(1.0005, 0.0), c(0.0, 0.0)];
    let file = DataFile::new(
        "nport-dc-over-one.s2p",
        &touchstone(&megahertz(20), over, ""),
    );
    let netlist = driven(&format!(
        "S1 p1 p2 0 thru\n.model thru S TSTONEFILE={}\n",
        file.0
    ));
    let op = engine().run_dc_op(&netlist).expect(".OP runs");
    let (_, values) = waveform(&netlist, "p2", 10e-9, 1e-9);
    // A thru: the source's 1 V over 50 Ω and 75 Ω.
    let want = 75.0 / 125.0;
    let got = op.try_voltage_named("p2").expect("p2 has a voltage");
    assert!((got - want).abs() < 1e-9, ".op gives {got}, a thru {want}");
    assert!(
        (values[0] - got).abs() < 1e-12,
        "the transient starts at {}, .op gives {got}",
        values[0]
    );
}

/// A short connector does not hold a slow circuit to steps of its own delay:
/// a 1 kHz sine over 1 ms takes about as many steps through the file of a
/// 100 ps line as through a wire, not the ten million of 100 ps each.
#[test]
fn a_short_connector_does_not_hold_a_slow_circuit_to_its_delay() {
    let frequencies: Vec<f64> = (0..=400).map(|k| k as f64 * 50e6).collect();
    let file = DataFile::new(
        "nport-slow-connector.s2p",
        &touchstone(
            &frequencies,
            |f| {
                let turn = Complex64::from_polar(1.0, -std::f64::consts::TAU * f * 100e-12);
                [c(0.0, 0.0), turn, turn, c(0.0, 0.0)]
            },
            "",
        ),
    );
    let deck = |network: &str| {
        Netlist::parse(&format!(
            "slow\nV1 src 0 SIN(0 1 1k)\nRs src p1 50\n{network}RL p2 0 1k\nCL p2 0 100n\n.end\n"
        ))
        .expect("deck parses")
    };
    let (wire, wired) = waveform(&deck("Rw p1 p2 1m\n"), "p2", 1e-3, 10e-6);
    let (times, values) = waveform(
        &deck(&format!(
            "S1 p1 p2 0 line\n.model line S TSTONEFILE={}\n",
            file.0
        )),
        "p2",
        1e-3,
        10e-6,
    );
    eprintln!("steps: wire {}, connector {}", wire.len(), times.len());
    assert!(
        times.len() <= 2 * wire.len(),
        "{} points through the connector, {} through a wire",
        times.len(),
        wire.len()
    );
    // The two differ by the integration tolerance, a part in a thousand.
    for (&time, &want) in wire.iter().zip(&wired) {
        let got = at(&times, &values, time);
        assert!(
            (got - want).abs() < 2e-3,
            "v(p2) at {time:e} s: connector {got}, wire {want}"
        );
    }
}

/// A delayed block's transient, checkpointed inside its window and resumed,
/// takes the uninterrupted run's steps to the bit, the line's history
/// included. The pulse's corner puts the uninterrupted run on the
/// checkpoint's time too, with an earlier edge still inside the line.
#[test]
fn a_delayed_blocks_run_resumes_from_a_checkpoint_onto_the_uninterrupted_steps() {
    use rspice_core::engine::{TransientResult, TransientStartupMode};
    let file = DataFile::new("nport-checkpoint-line.s2p", &long_line_file());
    let netlist = Netlist::parse(&format!(
        "delayed\nV1 src 0 PWL(0 0 10n 1 60n 0.2 400n 0.7)\nRs src p1 50\n\
         S1 p1 p2 0 line\n.model line S TSTONEFILE={}\nRL p2 0 75\n.end\n",
        file.0
    ))
    .expect("deck parses");
    let (stop, step, checkpoint_at) = (400e-9, 5e-9, 60e-9);
    let engine = engine();
    let mode = TransientStartupMode::OperatingPoint;
    let whole = engine
        .run_tran_with_startup_mode_and_abort(&netlist, stop, step, mode, &NoAbort)
        .expect("the run completes");
    let delayed = whole
        .node_names
        .iter()
        .any(|name| name.to_ascii_lowercase().contains(".__dly"));
    assert!(delayed, "the model keeps the line's delay");
    let (first, end) = engine
        .run_tran_checkpointed_at_with_startup_mode_and_abort(
            &netlist,
            (stop, step),
            checkpoint_at,
            mode,
            &NoAbort,
        )
        .expect("the run stops at its checkpoint");
    let checkpoint = end.into_checkpoint().expect("the run keeps a checkpoint");
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &checkpoint, stop, step, &NoAbort)
        .expect("the run resumes");
    let columns = |run: &TransientResult| -> Vec<Vec<u64>> {
        std::iter::once(&run.time)
            .chain(&run.voltages)
            .chain(&run.branch_currents)
            .map(|column| column.iter().map(|value| value.to_bits()).collect())
            .collect()
    };
    let joined: Vec<Vec<u64>> = columns(&first)
        .into_iter()
        .zip(columns(&resumed))
        .map(|(mut head, tail)| {
            head.extend_from_slice(&tail[1..]);
            head
        })
        .collect();
    assert_eq!(joined, columns(&whole));
}

/// No unknown of the block's realisation is a net or a current of the
/// deck's: its nodes are marked as private, and its only branches are its
/// ports'.
#[test]
fn a_transient_lists_none_of_the_blocks_own_unknowns() {
    let file = DataFile::new("nport-private-line.s2p", &long_line_file());
    let netlist = driven(&format!(
        "S1 p1 p2 0 line\n.model line S TSTONEFILE={}\n",
        file.0
    ));
    let run = engine()
        .run_tran(&netlist, 50e-9, 5e-9)
        .expect("the transient runs");
    let mut own = 0;
    for (name, kind) in run.node_names.iter().zip(&run.instance_unknowns) {
        if name.contains("__") {
            own += 1;
            assert_eq!(
                *kind,
                Some(rspice_core::solver::InstanceUnknown::Private),
                "{name}"
            );
        } else {
            assert_eq!(*kind, None, "{name}");
        }
    }
    assert!(own > 0, "the model has unknowns of its own");
    let mut currents = run
        .branch_names
        .iter()
        .filter(|name| name.starts_with("S1") || name.contains("__"))
        .collect::<Vec<_>>();
    currents.sort();
    assert_eq!(currents, ["S1#p1", "S1#p2"]);
}

/// Pole-zero analysis refuses a block whose model keeps a delay, by the
/// block's name and in words that say what to do.
#[test]
fn pole_zero_refuses_a_delayed_block_by_name() {
    let file = DataFile::new("nport-pz-line.s2p", &long_line_file());
    let netlist = Netlist::parse(&format!(
        "pole-zero\nV1 in 0 AC 1\nRs in a 50\nS1 a b 0 line\n.model line S TSTONEFILE={}\n\
         RL b 0 50\n.pz in 0 b 0 vol pz\n.end\n",
        file.0
    ))
    .expect("deck parses");
    let error = engine()
        .run_pz_from_card_with_abort(&netlist, &netlist.analyses[0], &NoAbort)
        .expect_err("a delay has no finite set of poles")
        .to_string();
    assert!(error.contains("S1") && error.contains("delay"), "{error}");
    assert!(!error.contains(".__t"), "{error}");
}

/// A block with gain can hold a node above every supply, so the bias search
/// does not keep the circuit's nodes within them: 5 V through a matched
/// amplifier of 12 dB is 20 V behind 50 Ω, against a diode and 1 kΩ.
#[test]
fn a_block_with_gain_biases_a_node_above_the_supply() {
    let amplifier = |_: f64| [c(0.0, 0.0), c(0.0, 0.0), c(4.0, 0.0), c(0.0, 0.0)];
    let file = DataFile::new(
        "nport-bias-amp.s2p",
        &touchstone(&megahertz(10), amplifier, ""),
    );
    let bias = |deck: String| {
        let netlist = Netlist::parse(&deck).expect("deck parses");
        engine()
            .run_dc_op(&netlist)
            .expect(".OP runs")
            .try_voltage_named("out")
            .expect("out has a voltage")
    };
    let tail = "D1 out k dx\nR1 k 0 1k\n.model dx D IS=1e-14\n.options reltol=1e-6\n.end\n";
    let want = bias(format!("stand-in\nV1 s 0 20\nRs s out 50\n{tail}"));
    let got = bias(format!(
        "amplifier\nV1 s 0 5\nRs s in 50\nS1 in out 0 amp\n.model amp S TSTONEFILE={}\n{tail}",
        file.0
    ));
    assert!(want > 15.0, "{want}");
    // Each solves to a part in 10⁶ of its 19 V.
    assert!((got - want).abs() < 4e-5, "block {got}, stand-in {want}");
}

#[test]
fn an_instance_touchstone_file_is_part_of_the_checkpoint() {
    let attenuator = |gain| {
        touchstone(
            &[0., 1e6, 1e9],
            |_| [c(0., 0.), c(gain, 0.), c(gain, 0.), c(0., 0.)],
            "",
        )
    };
    let file = DataFile::new("nport-checkpoint-gain.s2p", &attenuator(0.25));
    let deck = Netlist::parse(&format!(
        "attenuator\nV1 src 0 1\nRs src a 50\nYLIN pad a 0 b 0 file={}\nRl b 0 50\n.end\n",
        file.0
    ))
    .unwrap();
    let (_, end) = engine()
        .run_tran_checkpointed_with_abort(&deck, 1e-6, 1e-7, &NoAbort)
        .unwrap();
    let saved = end.into_checkpoint().unwrap();
    let resume = || engine().run_tran_resume_with_abort(&deck, &saved, 2e-6, 1e-7, &NoAbort);
    resume().unwrap();
    rspice_core::xspice::register_data_file(&file.0, attenuator(0.75)).unwrap();
    let Err(error) = resume() else {
        panic!("a changed transfer must reject the old state");
    };
    assert!(error.to_string().contains("different netlist"), "{error}");
}
