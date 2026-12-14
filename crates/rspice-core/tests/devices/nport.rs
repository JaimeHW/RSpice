//! The N-port block: it scatters as its Touchstone file does, renormalised
//! to other ports, stands in for the network the file describes at DC and in
//! AC, is as noisy as a passive network, gives back a file's noise
//! parameters from an S-parameter analysis, and in a transient runs its
//! file's rational model, a delay line's included, from the operating point
//! `.op` gives. Pole-zero analysis and the small-signal analyses around a
//! switch-event orbit run that model too.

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

/// A file of a matched lossless line of 5 ns at 50 Ω, from DC to 1 GHz: no
/// reflection, and a transmission that only turns.
fn line_file() -> String {
    let frequencies: Vec<f64> = (0..=200).map(|k| k as f64 * 5e6).collect();
    touchstone(
        &frequencies,
        |f| {
            let turn = Complex64::from_polar(1.0, -std::f64::consts::TAU * f * 5e-9);
            [c(0.0, 0.0), turn, turn, c(0.0, 0.0)]
        },
        "",
    )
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
    let file = DataFile::new("nport-tran-line.s2p", &line_file());
    let deck = |network: &str| {
        Netlist::parse(&format!(
            "line\nV1 src 0 PULSE(0 1 1n 0.5n 0.5n 3n 40n)\nRs src p1 50\n{network}\
             RL p2 0 50\n.end\n"
        ))
        .expect("deck parses")
    };
    let line = deck("T1 p1 0 p2 0 Z0=50 TD=5n\n");
    let block = deck(&format!(
        "S1 p1 p2 0 line\n.model line S TSTONEFILE={}\n",
        file.0
    ));
    let (times, want) = waveform(&line, "p2", 20e-9, 0.05e-9);
    let (block_times, got) = waveform(&block, "p2", 20e-9, 0.05e-9);
    for (&time, &want) in times.iter().zip(&want) {
        let got = at(&block_times, &got, time);
        assert!(
            (got - want).abs() < 1e-6,
            "v(p2) at {time:e} s: block {got}, line {want}"
        );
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
/// PAC and PNOISE on a shooting orbit read the block's file at every
/// sideband, as on a harmonic-balance carrier. Two clipping diodes ahead of
/// a resistive pad mix the input onto the even sidebands; the pad's file is
/// exact at every frequency, so the block's transfers and noise are the
/// pad's to rounding.
#[test]
fn periodic_small_signal_on_a_shooting_orbit_reads_the_file_at_every_sideband() {
    use rspice_core::analysis::{PacConfig, PacSweepType, PssConfig};
    let file = DataFile::new(
        "nport-shooting-pi.s2p",
        &touchstone(&[1e6, 1e8], pi_pad, ""),
    );
    let deck = |network: &str| {
        Netlist::parse(&format!(
            "clipped sine\nV1 in 0 SIN(0 5 1meg) AC 1\nRs in p1 50\nD1 p1 0 dclip\n\
             D2 0 p1 dclip\n{network}RL p2 0 50\n.model dclip D IS=1e-14 N=1\n.end\n"
        ))
        .expect("deck parses")
    };
    let run = |netlist: &Netlist| {
        let engine = engine();
        let point = engine
            .run_pss_operating_point_with_abort(
                netlist,
                PssConfig::new(1e6).with_tstab_periods(20),
                &NoAbort,
            )
            .expect("the orbit certifies");
        let pac = engine
            .run_pac_from_pss_with_abort(
                netlist,
                PacConfig::new()
                    .with_sweep(0.5e6, 1.5e6, 2)
                    .with_sweep_type(PacSweepType::Linear)
                    .with_sidebands(-2, 2)
                    .with_input_source("V1")
                    .with_output_node("p2"),
                &point,
                &NoAbort,
            )
            .expect("PAC runs on the orbit");
        let out = pac.result.node_index("p2").expect("v(p2) is solved");
        let transfers: Vec<Complex64> = (0..2)
            .flat_map(|index| (-2..=2).map(move |sideband| (index, sideband)))
            .map(|(index, sideband)| {
                pac.result
                    .get_sideband_data(index, sideband)
                    .expect("the sideband is published")
                    .node_voltages[out]
            })
            .collect();
        let noise = engine
            .run_pnoise_from_pss_with_abort(
                netlist,
                &[0.5e6],
                "p2",
                None,
                None,
                3,
                &point,
                &NoAbort,
            )
            .expect("PNOISE runs on the orbit")
            .output_noise[0];
        (transfers, noise)
    };
    let (want, want_noise) = run(&deck(PI_PAD));
    let (got, got_noise) = run(&deck(&format!(
        "S1 p1 p2 0 pi\n.model pi S TSTONEFILE={}\n",
        file.0
    )));
    let scale = want
        .iter()
        .fold(0.0_f64, |largest, value| largest.max(value.norm()));
    let mixed = want
        .iter()
        .enumerate()
        .filter(|(index, _)| index % 5 != 2)
        .fold(0.0_f64, |largest, (_, value)| largest.max(value.norm()));
    assert!(
        mixed > 1e-3 * scale,
        "the diodes mix the input onto other sidebands: {mixed:e} against {scale:e}"
    );
    for (index, (got, want)) in got.iter().zip(&want).enumerate() {
        assert!(
            (got - want).norm() <= 1e-9 * scale,
            "transfer {index}: block {got}, pad {want}"
        );
    }
    assert!(
        (got_noise - want_noise).abs() <= 1e-9 * want_noise,
        "output noise: block {got_noise:e}, pad {want_noise:e}"
    );
}
