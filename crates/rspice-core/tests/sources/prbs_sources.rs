//! End-to-end tests for the pseudo-random bit sequence source, HSPICE's
//! `LFSR(...)`.
//!
//! A voltage source's node equals the source at every accepted time point,
//! so the node is checked against the waveform written out here from the
//! HSPICE guide's register description: stage 1 takes the XOR of the tapped
//! stages, stage `n` is the output, and the seed's binary digits load stage 1
//! to stage `n`. Each bit lasts `1/rate` from `tdelay`; a ramp starts at its
//! edge and takes the rise or the fall time.

use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::engine::{Engine, QpssConfig, SimulationConfig};
use rspice_core::netlist::Netlist;

/// The register's output, stepped one stage at a time.
fn textbook_bits(taps: &[usize], seed: u64, count: usize) -> Vec<bool> {
    let length = *taps.iter().max().expect("taps");
    // stages[i] is stage i + 1.
    let mut stages: Vec<bool> = (1..=length)
        .map(|stage| seed >> (length - stage) & 1 == 1)
        .collect();
    (0..count)
        .map(|_| {
            let out = stages[length - 1];
            let feedback = taps.iter().fold(false, |acc, &tap| acc ^ stages[tap - 1]);
            stages.rotate_right(1);
            stages[0] = feedback;
            out
        })
        .collect()
}

struct Reference {
    levels: [f64; 2],
    rise: f64,
    fall: f64,
    bits: Vec<bool>,
    /// Where each edge starts, by edge index (edge `k` ends bit `k - 1`).
    edges: Vec<f64>,
}

impl Reference {
    fn new(levels: [f64; 2], [delay, bit, rise, fall]: [f64; 4], bits: Vec<bool>) -> Self {
        let edges = (0..bits.len()).map(|k| delay + k as f64 * bit).collect();
        Self {
            levels,
            rise,
            fall,
            bits,
            edges,
        }
    }

    fn level(&self, bit: bool) -> f64 {
        self.levels[usize::from(bit)]
    }

    /// Ramps never overlap here: every ramp is shorter than a bit.
    fn value(&self, time: f64) -> f64 {
        let mut value = self.level(self.bits[0]);
        for k in 1..self.bits.len() {
            let (before, now) = (self.bits[k - 1], self.bits[k]);
            let edge = self.edges[k];
            if time <= edge {
                break;
            }
            if before == now {
                continue;
            }
            let duration = if now { self.rise } else { self.fall };
            let progress = ((time - edge) / duration).min(1.0);
            value = self.level(before) + (self.level(now) - self.level(before)) * progress;
        }
        value
    }

    /// Every ramp's start and end before `stop`.
    fn ramp_times(&self, stop: f64) -> Vec<f64> {
        let mut times = Vec::new();
        for k in 1..self.bits.len() {
            if self.bits[k] != self.bits[k - 1] && self.edges[k] < stop {
                let duration = if self.bits[k] { self.rise } else { self.fall };
                times.push(self.edges[k]);
                times.push(self.edges[k] + duration);
            }
        }
        times.retain(|&time| time < stop);
        times
    }
}

fn transient(deck: &str, node: &str, stop: f64, step: f64) -> (Vec<f64>, Vec<f64>) {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, stop, step)
        .expect("the transient runs");
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .expect("the node is reported");
    (result.time.clone(), result.voltages[index].clone())
}

#[test]
fn the_node_follows_the_register_with_a_delay_and_unequal_edges() {
    let deck = "* lfsr into a resistor\n\
                V1 out 0 LFSR(0.5 2.5 3n 0.2n 0.45n 1g 19 [7, 6])\n\
                R1 out 0 1k\n\
                .end\n";
    let stop = 60e-9;
    let reference = Reference::new(
        [0.5, 2.5],
        [3e-9, 1e-9, 0.2e-9, 0.45e-9],
        textbook_bits(&[7, 6], 19, 80),
    );
    let (time, out) = transient(deck, "out", stop, 0.1e-9);
    for (&t, &v) in time.iter().zip(&out) {
        let expected = reference.value(t);
        assert!(
            (v - expected).abs() <= 1e-9,
            "V(out) at {t:e} s is {v}, the register plays {expected}"
        );
    }
    // Every ramp's start and end is a time point.
    for ramp in reference.ramp_times(stop) {
        assert!(
            time.iter().any(|&t| (t - ramp).abs() <= 1e-21),
            "no time point at the ramp corner {ramp:e} s"
        );
    }
}

/// An RC driven by the source matches its exact response to the waveform's
/// ramps at every ramp corner, as ngspice, QSPICE and Xyce driven by a PWL
/// of the same bits do.
#[test]
fn an_rc_driven_by_the_register_follows_its_exact_response() {
    let (resistance, capacitance) = (1e3, 0.4e-12);
    let tau = resistance * capacitance;
    let deck = "* lfsr into an RC\n\
                V1 in 0 LFSR(0.2 1.3 2.3n 0.1n 0.17n 1g 37 [7, 6])\n\
                R1 in out 1k\n\
                C1 out 0 0.4p\n\
                .options reltol=1e-9 abstol=1e-15 vntol=1e-12\n\
                .end\n";
    let stop = 60e-9;
    let reference = Reference::new(
        [0.2, 1.3],
        [2.3e-9, 1e-9, 0.1e-9, 0.17e-9],
        textbook_bits(&[7, 6], 37, 80),
    );
    let corners = reference.ramp_times(stop);
    // The input is linear between corners, so the RC's response is exact
    // on each piece: v' = (a + b s - v) / tau.
    let exact = |time: f64| {
        let mut knots = vec![0.0];
        knots.extend(corners.iter().copied().filter(|&corner| corner < time));
        knots.push(time);
        let mut v = reference.value(0.0);
        for pair in knots.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let (a, b) = (
                reference.value(start),
                (reference.value(end) - reference.value(start)) / (end - start),
            );
            let span = end - start;
            v = a + b * span - b * tau + (v - a + b * tau) * (-span / tau).exp();
        }
        v
    };
    let (time, out) = transient(deck, "out", stop, 1e-12);
    for corner in corners.iter().filter(|&&corner| corner > 3e-9) {
        let index = time
            .iter()
            .position(|&t| (t - corner).abs() <= 1e-21)
            .unwrap_or_else(|| panic!("no time point at the ramp corner {corner:e} s"));
        let expected = exact(*corner);
        assert!(
            (out[index] - expected).abs() <= 1e-6 * 1.1,
            "V(out) at {corner:e} s is {}, the RC's exact response {expected}",
            out[index]
        );
    }
}

/// `DC` and `AC` values written before the function work as for any other
/// transient waveform: the small-signal analysis sees the AC value, the
/// transient the bits.
#[test]
fn dc_and_ac_values_ride_along_with_the_bits() {
    let deck = "* lfsr with ac\n\
                V1 in 0 DC 0.25 AC 1 LFSR(0 1 0 50p 50p 1g 1 [7, 6])\n\
                R1 in out 1k\n\
                C1 out 0 1p\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let frequency = 1e8;
    let results = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[frequency])
        .expect("the AC analysis solves");
    let result = &results[0];
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("the node is reported");
    let wrc = std::f64::consts::TAU * frequency * 1e3 * 1e-12;
    let expected = 1.0 / (1.0 + wrc * wrc).sqrt();
    let magnitude = result.voltages[index].norm();
    assert!(
        (magnitude - expected).abs() <= 1e-9,
        "|V(out)| = {magnitude}, the RC passes {expected}"
    );
    let (time, input) = transient(deck, "in", 20e-9, 0.1e-9);
    let reference = Reference::new(
        [0.0, 1.0],
        [0.0, 1e-9, 50e-12, 50e-12],
        textbook_bits(&[7, 6], 1, 30),
    );
    for (&t, &v) in time.iter().zip(&input).filter(|&(&t, _)| t > 0.0) {
        assert!(
            (v - reference.value(t)).abs() <= 1e-9,
            "V(in) at {t:e} s is {v}"
        );
    }
}

#[test]
fn the_operating_point_sees_the_first_bit() {
    for (seed, expected) in [(19, 2.5), (18, 0.5)] {
        let deck = format!(
            "* lfsr bias\nV1 out 0 LFSR(0.5 2.5 3n 0.2n 0.45n 1g {seed} [7, 6])\nR1 out 0 1k\n.end\n"
        );
        let value = super::op_point::op_voltage(&deck, "out");
        assert_eq!(value, expected, "seed {seed} starts with bit {}", seed & 1);
    }
}

#[test]
fn periodic_jitter_moves_each_edge_by_its_ideal_time() {
    let (amplitude, frequency) = (40e-12, 37e6);
    let deck = format!(
        "* jittered lfsr\nV1 out 0 LFSR(0 1 0 50p 50p 1g 1 [7, 6]) PJAMP={amplitude} PJFREQ={frequency}\n\
         R1 out 0 1k\n.end\n"
    );
    let mut reference = Reference::new(
        [0.0, 1.0],
        [0.0, 1e-9, 50e-12, 50e-12],
        textbook_bits(&[7, 6], 1, 60),
    );
    for edge in &mut reference.edges {
        *edge += amplitude * (std::f64::consts::TAU * frequency * *edge).cos();
    }
    let stop = 50e-9;
    let (time, out) = transient(&deck, "out", stop, 0.1e-9);
    for (&t, &v) in time.iter().zip(&out) {
        let expected = reference.value(t);
        assert!(
            (v - expected).abs() <= 1e-9,
            "V(out) at {t:e} s is {v}, the jittered register plays {expected}"
        );
    }
    for ramp in reference.ramp_times(stop) {
        assert!(
            time.iter().any(|&t| (t - ramp).abs() <= 1e-21),
            "no time point at the jittered ramp corner {ramp:e} s"
        );
    }
}

/// HB, PSS and QPSS name the source and say why, rather than solving.
#[test]
fn periodic_analyses_refuse_a_bit_sequence_by_name() {
    let deck = "* lfsr and a tone\n\
                V1 a 0 LFSR(0 1 0 50p 50p 1g 1 [7, 6])\n\
                V2 b 0 SIN(0 1 1meg)\n\
                R1 a b 1k\n\
                R2 b 0 1k\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let refusals = [
        engine
            .run_hb(&netlist, HbConfig::new(1e6).with_harmonics(4))
            .map(drop),
        engine.run_pss(&netlist, PssConfig::new(1e6)).map(drop),
        engine
            .run_qpss(&netlist, QpssConfig::new(vec![1e6, 1.5e6], vec![1, 1]))
            .map(drop),
    ];
    for (analysis, refusal) in ["harmonic-balance", "PSS", "quasi-periodic"]
        .into_iter()
        .zip(refusals)
    {
        let error = refusal.expect_err("a bit sequence has no tone");
        match &error {
            rspice_core::SimulationError::UnsupportedCapability(refusal) => {
                assert_eq!(refusal.capability, "analysis.periodic.bit_sequence");
            }
            other => panic!("expected a capability refusal, got {other}"),
        }
        let text = error.to_string();
        assert!(
            text.to_ascii_lowercase()
                .contains("source 'v1' plays a pseudo-random bit sequence")
                && text.contains(analysis),
            "{text}"
        );
    }
}

/// A register that never leaves its level is a DC source to every analysis.
#[test]
fn a_sequence_that_never_changes_drives_a_periodic_analysis_as_dc() {
    // Equal levels: the bits change, the level does not.
    let deck = "* flat lfsr and a tone\n\
                V1 a 0 LFSR(1 1 0 50p 50p 1g 1 [7, 6])\n\
                V2 b 0 SIN(0 1 1meg)\n\
                R1 a b 1k\n\
                R2 b 0 1k\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(1e6).with_harmonics(4))
        .expect("a constant level is DC");
}
