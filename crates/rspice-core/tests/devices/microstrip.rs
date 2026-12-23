//! Microstrip: a strip, a coupled pair and an open end follow their published
//! formulas in every analysis. AC and harmonic balance read them at the very
//! frequency; a transient and a shooting orbit run a passive model of them,
//! and come as close as that model's own report says. A lossy line is as
//! noisy as it must be in thermal equilibrium.

use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::device::microstrip::{
    CoupledMicrostrip, Dispersion, Microstrip, StaticFormulas, Substrate,
};
use rspice_core::device::nport::{
    ClosedForm,
    closed_form::{Formulas, Pieces},
};
use rspice_core::notice::{EngineNotice, NoticeCollector};
use rspice_core::{Complex64, Engine, Netlist, SimulationConfig};
use std::f64::consts::TAU;

/// A strip 1 mm above its ground.
#[derive(Clone, Copy)]
struct Strip {
    permittivity: f64,
    loss_tangent: f64,
    width: f64,
    length: f64,
}

/// The parts' own default: 10 mm of 1 mm wide strip on alumina.
const ALUMINA: Strip = Strip {
    permittivity: 9.8,
    loss_tangent: 2e-4,
    width: 1e-3,
    length: 1e-2,
};
const FR4: Strip = Strip {
    permittivity: 4.5,
    loss_tangent: 0.02,
    width: 1.9e-3,
    length: 0.1,
};

impl Strip {
    fn substrate(self) -> Substrate {
        Substrate {
            permittivity: self.permittivity,
            height: 1e-3,
            loss_tangent: self.loss_tangent,
            metal_thickness: 35e-6,
            resistivity: 0.022e-6,
            roughness: 0.15e-6,
        }
    }

    fn formulas(self) -> Microstrip {
        Microstrip::new(
            self.substrate(),
            self.width,
            StaticFormulas::HammerstadJensen,
            Dispersion::KirschningJansen,
        )
    }

    fn network(self) -> ClosedForm {
        ClosedForm::new(Formulas::Line {
            strip: self.formulas(),
            length: self.length,
        })
    }

    /// The code model's card, `between` two pairs of nodes.
    fn card(self, name: &str, between: [&str; 2], extra: &str) -> String {
        let [near, far] = between;
        format!(
            "A{name} %hd({near}) %hd({far}) %vd({near}) %vd({far}) m{name}\n\
             .model m{name} mlin(er={} tand={} w={} l={} {extra})\n",
            self.permittivity, self.loss_tangent, self.width, self.length
        )
    }

    /// The card of two such strips `gap` apart: `a` and `b` end one, `d` and
    /// `c` the other.
    fn pair_card(self, gap: f64) -> String {
        format!(
            "A1 %hd(a 0) %hd(b 0) %hd(c 0) %hd(d 0) %vd(a 0) %vd(b 0) %vd(c 0) %vd(d 0) m1\n\
             .model m1 cpmlin(er={} tand={} w={} s={gap} l={})\n",
            self.permittivity, self.loss_tangent, self.width, self.length
        )
    }

    /// The line's impedance at low frequency.
    fn ohms(self) -> f64 {
        self.formulas().low_impedance()
    }

    /// How far a scattering entry of the model in time may be from the
    /// formulas' at `frequency`: reflected, and passed.
    fn model_error(self, pieces: &Pieces, frequency: f64) -> [f64; 2] {
        let wave = self.formulas().wave(frequency);
        let (loss, phase) = (wave.attenuation * self.length, wave.phase * self.length);
        pieces.lines[0]
            .report
            .errors(frequency / pieces.band_hz, loss, phase)
            .unwrap_or_else(|| panic!("{frequency} Hz is past the model's band"))
    }
}

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"))
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn index_of(names: &[String], node: &str) -> usize {
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no node {node} in {names:?}"))
}

/// The AC voltages of `nodes` at each of `frequencies`.
fn ac<const N: usize>(
    netlist: &Netlist,
    frequencies: &[f64],
    nodes: [&str; N],
) -> Vec<[Complex64; N]> {
    let points = engine().run_ac(netlist, frequencies).expect(".AC runs");
    points
        .iter()
        .map(|point| nodes.map(|node| point.voltages[index_of(&point.node_names, node)]))
        .collect()
}

/// `STEPS` instants of the last period of a transient over `periods` of them,
/// for each of `nodes`.
const STEPS: usize = 400;

fn last_period<const N: usize>(
    netlist: &Netlist,
    frequency: f64,
    periods: usize,
    nodes: [&str; N],
) -> [Vec<f64>; N] {
    let period = 1.0 / frequency;
    let step = period / STEPS as f64;
    let run = engine()
        .run_tran(netlist, periods as f64 * period, step)
        .expect("the transient runs");
    let start = (periods - 1) as f64 * period;
    nodes.map(|node| {
        let values = &run.voltages[index_of(&run.node_names, node)];
        (0..STEPS)
            .map(|k| at(&run.time, values, start + k as f64 * step))
            .collect()
    })
}

/// `values` at `time`, linearly between the points of `times`.
fn at(times: &[f64], values: &[f64], time: f64) -> f64 {
    let after = times
        .partition_point(|&t| t < time)
        .clamp(1, times.len() - 1);
    let (t0, t1) = (times[after - 1], times[after]);
    let share = (time - t0) / (t1 - t0);
    values[after - 1] + share * (values[after] - values[after - 1])
}

/// Harmonic `k` of a period's `samples`, as `v = Re(Σ c·e^{jkωt})`.
fn harmonic(samples: &[f64], k: usize) -> Complex64 {
    let n = samples.len() as f64;
    let sum: Complex64 = samples
        .iter()
        .enumerate()
        .map(|(i, v)| Complex64::from_polar(*v, -TAU * (k * i) as f64 / n))
        .sum();
    sum * if k == 0 { 1.0 } else { 2.0 } / n
}

/// What the time steps add to the error of a unit wave that turns by `phase`:
/// the trapezoidal rule runs a frequency `ω` at `ω·(1 + (ωh)²/12)`, and
/// reading between two steps is off by `(ωh)²/8`.
fn step_error(phase: f64) -> f64 {
    let turn = TAU / STEPS as f64;
    turn * turn * (phase / 12.0 + 1.0 / 8.0)
}

/// Between ends of the line's own low-frequency impedance a source of 2 V
/// sends in 1 V, so the far end stands at the line's S21 and the near end at
/// 1 + S11: the settled transient is off by the model's own errors and no
/// more. Harmonic balance reads the formulas and is AC.
#[test]
fn a_sine_through_a_strip_settles_to_its_ac_transfer() {
    let of_length = |strip: Strip, length: f64| Strip { length, ..strip };
    for strip in [
        of_length(ALUMINA, 1e-4),
        of_length(ALUMINA, 1e-3),
        ALUMINA,
        FR4,
    ] {
        let r = strip.ohms();
        let pieces = strip.network().pieces(&NoAbort).expect("a model");
        for frequency in [1e9, 5e9, 1e10] {
            let netlist = parse(&format!(
                "strip\nV1 in 0 SIN(0 2 {frequency}) AC 2\nR1 in a {r}\n{}R2 b 0 {r}\n\
                 .options reltol=1e-6\n.end\n",
                strip.card("1", ["a 0", "b 0"], "")
            ));
            let exact = ac(&netlist, &[frequency], ["a", "b"])[0];
            let config = HbConfig::new(frequency).with_harmonics(2);
            // Each row meets the solve's tolerance times its terms, some
            // volts over r.
            let hb_bound = 10.0 * (config.tolerance + config.abstol * r);
            let hb = engine().run_hb(&netlist, config).expect(".HB runs");
            let settled = last_period(&netlist, frequency, 24, ["a", "b"]);
            let phase = strip.formulas().wave(frequency).phase * strip.length;
            let errors = strip.model_error(&pieces, frequency);
            for (k, node) in ["a", "b"].into_iter().enumerate() {
                // A sine is -j as a cosine's phasor.
                let wanted = exact[k] * Complex64::new(0.0, -1.0);
                let index = index_of(&hb.result.node_names, node);
                let balanced = hb.result.spectral_voltages[index].coefficients[1];
                assert!(
                    (balanced - wanted).norm() < hb_bound,
                    "V({node}) of {} m at {frequency} Hz: HB {balanced}, AC {wanted}",
                    strip.length
                );
                let got = harmonic(&settled[k], 1);
                let allowed = errors[k] + step_error(phase);
                assert!(
                    (got - wanted).norm() < allowed,
                    "V({node}) of {} m at {frequency} Hz: transient {got}, AC {wanted}, \
                     {} apart, past {allowed}",
                    strip.length,
                    (got - wanted).norm()
                );
            }
        }
    }
}

/// Two strips side by side, one of them driven. Their even and their odd mode
/// arrive after different delays and are both reflected at both ends, for ten
/// passes here: arrivals must not multiply, and each port settles to AC.
///
/// The source sends in 1 V, so each port stands at a scattering entry, half
/// the sum or the difference of the two modes'. A mode's errors are given for
/// its own impedance, and grow by no more than the ratio to the ports'.
#[test]
fn a_sine_through_a_pair_settles_to_its_ac_transfer() {
    let (strip, gap, r, frequency) = (FR4, 0.3e-3, 50.0, 4e9);
    let strips = CoupledMicrostrip::new(
        strip.substrate(),
        strip.width,
        gap,
        StaticFormulas::HammerstadJensen,
        Dispersion::KirschningJansen,
    );
    let length = strip.length;
    let network = ClosedForm::new(Formulas::Pair { strips, length });
    let pieces = network.pieces(&NoAbort).expect("a model");
    let allowed: f64 = strips
        .low_impedances()
        .into_iter()
        .zip(strips.waves(frequency))
        .zip(&pieces.lines)
        .map(|((own, wave), model)| {
            let (loss, phase) = (wave.attenuation * length, wave.phase * length);
            let [near, across] = model
                .report
                .errors(frequency / pieces.band_hz, loss, phase)
                .expect("the model reaches 4 GHz");
            (own / r).max(r / own) * (near + across + step_error(phase)) / 2.0
        })
        .sum();
    let ports = ["a", "b", "c", "d"];
    let netlist = parse(&format!(
        "pair\nV1 in 0 SIN(0 2 {frequency}) AC 2\nR1 in a {r}\nR2 b 0 {r}\nR3 c 0 {r}\n\
         R4 d 0 {r}\n{}.options reltol=1e-6\n.end\n",
        strip.pair_card(gap)
    ));
    let exact = ac(&netlist, &[frequency], ports)[0];
    let settled = last_period(&netlist, frequency, 24, ports);
    for ((node, exact), settled) in ports.into_iter().zip(exact).zip(&settled) {
        let wanted = exact * Complex64::new(0.0, -1.0);
        let got = harmonic(settled, 1);
        assert!(
            (got - wanted).norm() < allowed,
            "V({node}): transient {got}, AC {wanted}, {} apart, past {allowed}",
            (got - wanted).norm()
        );
    }
}

/// Both strips of a pair driven alike: the odd mode carries nothing but
/// roundings of the even one, at every step of a transient and of a shooting
/// orbit.
#[test]
fn strips_driven_alike_run_alike() {
    let (strip, gap, r, frequency) = (ALUMINA, 0.5e-3, 50.0, 4e9);
    let netlist = parse(&format!(
        "alike\nV1 in 0 SIN(0 2 {frequency})\nR1 in a {r}\nR2 b 0 {r}\nR3 c 0 {r}\nR4 in d {r}\n{}.end\n",
        strip.pair_card(gap)
    ));
    let [b, c] = last_period(&netlist, frequency, 8, ["b", "c"]);
    let config = PssConfig::new(frequency).with_tstab_periods(4);
    let pss = engine()
        .run_pss(&netlist, config)
        .expect("PSS converges")
        .result;
    let orbit = |node| &pss.waveforms[index_of(&pss.node_names, node)].values;
    for (what, b, c) in [("transient", &b, &c), ("orbit", orbit("b"), orbit("c"))] {
        // Roundings of a volt, however often they are passed on.
        let apart = b.iter().zip(c).map(|(b, c)| (b - c).abs());
        let apart = apart.fold(0.0, f64::max);
        assert!(apart < 1e-9, "{what}: the far ends are {apart} V apart");
    }
}

/// A diode behind the default strip. The strip's model in time changes the
/// waves that leave it by at most its own errors times the waves that enter
/// it. The load, a diode, a resistor and a capacitor side by side, gives back
/// no more of a change than reaches it, so the far end's waveform moves by
/// at most twice that over one less the strip's own reflection.
#[test]
fn a_diode_behind_a_strip_settles_to_its_harmonic_balance() {
    const HARMONICS: usize = 24;
    let (strip, frequency) = (ALUMINA, 1e9);
    let r = strip.ohms();
    let netlist = parse(&format!(
        "diode behind a strip\nV1 in 0 SIN(0 2 {frequency})\nR1 in a {r}\n{}D1 b 0 dm\n\
         R2 b 0 200\nC2 b 0 0.2p\n.model dm D IS=1e-14 N=1 RS=5\n.options reltol=1e-6\n.end\n",
        strip.card("1", ["a 0", "b 0"], "")
    ));
    let config = HbConfig::new(frequency).with_harmonics(HARMONICS);
    let hb = engine().run_hb(&netlist, config).expect(".HB runs");
    let far = &hb.result.spectral_voltages[index_of(&hb.result.node_names, "b")].coefficients;
    // The diode clips.
    assert!(far[2].norm() > 0.01, "{:?}", far[2]);

    let network = strip.network();
    let pieces = network.pieces(&NoAbort).expect("a model");
    let (mut moved, mut reflected) = (0.0, 0.0_f64);
    for (k, &voltage) in far.iter().enumerate().skip(1) {
        let f = k as f64 * frequency;
        let s = network.at(f);
        // The source's wave, and the one the load sends back.
        let sent = Complex64::new(0.0, if k == 1 { -1.0 } else { 0.0 });
        let back = (voltage - s[2] * sent) / (1.0 + s[3]);
        let [near, across] = strip.model_error(&pieces, f);
        let phase = strip.formulas().wave(f).phase * strip.length;
        let steps = (k * k) as f64 * step_error(phase);
        moved += (across + steps) * sent.norm() + (near + steps) * back.norm();
        reflected = reflected.max(s[3].norm());
    }
    let allowed = 2.0 * moved / (1.0 - reflected);
    let [settled] = last_period(&netlist, frequency, 24, ["b"]);
    for (k, wanted) in far.iter().enumerate().take(6) {
        let off = (harmonic(&settled, k) - wanted).norm();
        assert!(off < allowed, "harmonic {k}: {off} apart, past {allowed}");
    }
}

/// A shooting orbit and a transient run the same model in time.
#[test]
fn a_shooting_orbit_through_a_strip_is_the_settled_transient() {
    let strip = Strip {
        length: 1e-4,
        ..ALUMINA
    };
    let frequency = 1e9;
    let netlist = parse(&format!(
        "clipped sine through a strip\nV1 in 0 SIN(0 2 {frequency})\nR1 in a 50\n\
         {}D1 b 0 dm\nR2 b 0 50\n.model dm D IS=1e-14 N=1\n.options reltol=1e-6\n.end\n",
        strip.card("1", ["a 0", "b 0"], "")
    ));
    let config = PssConfig::new(frequency)
        .with_tstab_periods(4)
        .with_tolerance(1e-9);
    let pss = engine()
        .run_pss(&netlist, config)
        .expect("PSS converges")
        .result;
    let orbit = &pss.waveforms[index_of(&pss.node_names, "b")].values;
    let [settled] = last_period(&netlist, frequency, 24, ["b"]);
    let sample = |k: usize| {
        at(
            &pss.time,
            orbit,
            pss.time[0] + k as f64 / STEPS as f64 / frequency,
        )
    };
    let period: Vec<f64> = (0..STEPS).map(sample).collect();
    for k in 0..6 {
        let off = (harmonic(&settled, k) - harmonic(&period, k)).norm();
        // Its first harmonic is near 1 V, and harmonic k is off by k² times
        // what the first is.
        let allowed = (k * k).max(1) as f64 * step_error(1.0);
        assert!(off < allowed, "harmonic {k}: {off} apart, past {allowed}");
    }
}

/// In thermal equilibrium the noise across an open port of a passive circuit
/// is `4·k·T·Re(Z)`, `Z` its impedance there. Lossy strips ended by resistors
/// of their own temperature make their share of it.
#[test]
fn strips_are_as_noisy_as_their_losses() {
    const BOLTZMANN: f64 = 1.380_649e-23;
    const KELVIN: f64 = 300.15;
    let strip = Strip { length: 0.3, ..FR4 };
    let one = strip.card("1", ["a 0", "b 0"], "");
    let two = strip.pair_card(0.3e-3) + "R2 c 0 60\nR3 d 0 40\n";
    for (what, strips) in [("one strip", one), ("a pair", two)] {
        let circuit = |sources: &str| {
            parse(&format!(
                "noisy {what}\n{sources}R1 in b 75\n{strips}.options temp=27\n.end\n"
            ))
        };
        let frequencies = [1e8, 1e9, 5e9];
        let noise = engine()
            .run_noise_named_with_input_source_and_abort(
                &circuit("V1 in 0 DC 0 AC 1\n"),
                "a",
                None,
                "V1",
                &frequencies,
                KELVIN,
                &NoAbort,
            )
            .expect(".NOISE runs");
        let impedance = ac(
            &circuit("V1 in 0 0\nI1 0 a DC 0 AC 1\n"),
            &frequencies,
            ["a"],
        );
        for (point, [z]) in noise.iter().zip(impedance) {
            let wanted = 4.0 * BOLTZMANN * KELVIN * z.re;
            let got = point.output_noise_density;
            assert!(
                (got / wanted - 1.0).abs() < 1e-6,
                "{what}, {} Hz: {got} V²/Hz, and {wanted} in equilibrium",
                point.frequency
            );
        }
    }
}

/// Each port of a strip has a reference of its own, and only the voltage
/// across a port counts.
#[test]
fn a_strips_ports_float() {
    let deck = |near: &str, far: &str| {
        parse(&format!(
            "floating strip\nVN n 0 DC 5 AC 0.3\nVF f 0 DC -2 AC 0.7 90\nV1 in {near} DC 1 AC 1\n\
             R1 in a 50\n{}R2 b {far} 75\n.end\n",
            FR4.card("1", [&format!("a {near}"), &format!("b {far}")], "")
        ))
    };
    let frequencies = [1e8, 2e9];
    let grounded = ac(&deck("0", "0"), &frequencies, ["a", "b"]);
    let lifted = ac(&deck("n", "f"), &frequencies, ["a", "b", "n", "f"]);
    for ([a, b], [la, lb, n, f]) in grounded.into_iter().zip(lifted) {
        assert!((la - n - a).norm() < 1e-9 && (lb - f - b).norm() < 1e-9);
    }
}

/// The wave a strip gives back never has more energy than the wave it has
/// taken in so far, whatever the edges: here 1 ps, far above the formulas'
/// band, into a strip that is open at its far end.
#[test]
fn a_strip_makes_no_energy_of_a_fast_edge() {
    let r = ALUMINA.ohms();
    let netlist = parse(&format!(
        "fast edges\nV1 in 0 PULSE(0 2 10p 1p 1p 40p 200p)\nR1 in a {r}\n{}R2 b 0 1meg\n\
         .options reltol=1e-6\n.end\n",
        ALUMINA.card("1", ["a 0", "b 0"], "")
    ));
    let run = engine()
        .run_tran(&netlist, 2e-9, 0.2e-12)
        .expect("the transient runs");
    let of = |node: &str| &run.voltages[index_of(&run.node_names, node)];
    let (source, near) = (of("in"), of("a"));
    let (mut taken, mut given) = (0.0, 0.0);
    for k in 1..run.time.len() {
        let step = run.time[k] - run.time[k - 1];
        let mean = |wave: &dyn Fn(usize) -> f64| (wave(k - 1).powi(2) + wave(k).powi(2)) / 2.0;
        taken += step * mean(&|k| source[k] / 2.0);
        given += step * mean(&|k| near[k] - source[k] / 2.0);
        assert!(
            given <= taken * (1.0 + 1e-3),
            "at {} s: {given} given of {taken} taken",
            run.time[k]
        );
    }
    assert!(taken > 0.0 && given > 0.5 * taken, "{given} of {taken}");
}

/// A formula set a device does not have is said, by the device's name, and
/// its default set runs.
#[test]
fn a_choice_a_strip_does_not_have_is_said_and_runs_the_default() {
    let deck = |extra: &str| {
        parse(&format!(
            "choice\nV1 in 0 AC 1\nR1 in a 50\n{}R2 b 0 50\n.end\n",
            ALUMINA.card("1", ["a 0", "b 0"], extra)
        ))
    };
    let notices = |netlist: &Netlist| {
        let collector = NoticeCollector::new();
        let installed = collector.install();
        let solved = ac(netlist, &[1e10], ["a", "b"]);
        drop(installed);
        let recorded: Vec<EngineNotice> = collector
            .take()
            .into_iter()
            .map(|recorded| recorded.notice)
            .collect();
        (solved, recorded)
    };
    let (default, none) = notices(&deck(""));
    assert!(none.is_empty(), "{none:?}");
    let (solved, recorded) = notices(&deck("tranmodel=1"));
    assert_eq!(solved, default);
    let [EngineNotice::MicrostripTransientModel { element }] = recorded.as_slice() else {
        panic!("one notice, not {recorded:?}");
    };
    assert_eq!(
        rspice_core::notice::microstrip_transient_model_message(element),
        "A1 sets TRANMODEL, which has no effect in RSpice: a transient always includes the \
         line's losses and dispersion."
    );
    let (solved, recorded) = notices(&deck("model=1"));
    assert_eq!(solved, default);
    let [EngineNotice::MicrostripFormulas { element, choice }] = recorded.as_slice() else {
        panic!("one notice, not {recorded:?}");
    };
    assert_eq!(
        rspice_core::notice::microstrip_formulas_message(element, choice),
        "A1 asks for substrate model 1, which a single microstrip line does not have. It runs \
         with Hammerstad and Jensen's formulas (0) instead; Wheeler (2) and Schneider (3) are \
         the others."
    );
}
