//! The N-port block in the frequency-domain analyses: it scatters as its
//! Touchstone file does, stands in for the network the file describes at DC
//! and in AC, is as noisy as a passive network, and gives back a file's noise
//! parameters from an S-parameter analysis.

use rspice_core::abort_signal::NoAbort;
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

#[test]
fn time_domain_analyses_refuse_the_block_by_name() {
    let file = DataFile::new("nport-tran-pad.s2p", &touchstone(&megahertz(10), pad, ""));
    let deck = format!(
        "transient\nV1 src 0 PULSE(0 1 0 1n 1n 10n 20n)\nRs src p1 50\nS1 p1 p2 0 pad\n\
         .model pad S TSTONEFILE={}\nRL p2 0 75\n.tran 1n 40n\n.end\n",
        file.0
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let error = engine()
        .run_tran(&netlist, 40e-9, 1e-9)
        .expect_err("the block has no time-domain model yet")
        .to_string();
    assert!(error.contains("N-port 'S1'"), "{error}");
}
