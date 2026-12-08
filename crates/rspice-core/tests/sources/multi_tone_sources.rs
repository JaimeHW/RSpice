//! Multi-tone sine sources in transient and at the operating point.
//!
//! `SIN(VO VA FREQ TD THETA PHASE) TONE(VA2 FREQ2 PHASE2) ...` is
//!
//! ```text
//! v(t) = VO + exp(-THETA (t - TD)) * sum_k VA_k sin(2 pi FREQ_k (t - TD) + PHASE_k)   t >= TD
//! v(t) = VO + sum_k VA_k sin(PHASE_k)                                                 t <  TD
//! ```
//!
//! which is exactly a series stack of one-tone SINs sharing TD and THETA.
//! Each deck carries both: the multi-tone source drives `multi`, a stack of
//! one-tone SINs drives `stack`, so both are sampled at the same accepted
//! timepoints and checked against the closed form above.

use std::f64::consts::PI;

use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

use super::op_point::op_voltage;

const RELATIVE: f64 = 1e-9;

/// One tone: amplitude, frequency in hertz, phase in degrees.
type Tone = (f64, f64, f64);

struct Source<'a> {
    offset: f64,
    delay: f64,
    damping: f64,
    tones: &'a [Tone],
}

impl Source<'_> {
    fn closed_form(&self, time: f64) -> f64 {
        let elapsed = (time - self.delay).max(0.0);
        let sum: f64 = self
            .tones
            .iter()
            .map(|&(amplitude, frequency, phase)| {
                amplitude * (2.0 * PI * frequency * elapsed + phase.to_radians()).sin()
            })
            .sum();
        self.offset + (-self.damping * elapsed).exp() * sum
    }

    fn scale(&self) -> f64 {
        self.offset.abs()
            + self
                .tones
                .iter()
                .map(|(amplitude, ..)| amplitude.abs())
                .sum::<f64>()
    }

    /// The multi-tone card on `multi` and its series stack of SINs on `stack`.
    fn deck(&self) -> String {
        let (first, added) = self.tones.split_first().expect("a tone");
        let sin = |offset: f64, (amplitude, frequency, phase): Tone| {
            format!(
                "SIN({offset} {amplitude} {frequency} {} {} {phase})",
                self.delay, self.damping
            )
        };
        let mut deck = format!("multi-tone source\nVM multi 0 {}", sin(self.offset, *first));
        for (amplitude, frequency, phase) in added {
            deck.push_str(&format!(" TONE({amplitude} {frequency} {phase})"));
        }
        deck.push_str("\nRM multi 0 1k\n");
        let count = self.tones.len();
        for (index, tone) in self.tones.iter().enumerate() {
            let top = if index == 0 {
                "stack".to_owned()
            } else {
                format!("s{index}")
            };
            let bottom = if index + 1 == count {
                "0".to_owned()
            } else {
                format!("s{}", index + 1)
            };
            let offset = if index == 0 { self.offset } else { 0.0 };
            deck.push_str(&format!(
                "VS{index} {top} {bottom} {}\n",
                sin(offset, *tone)
            ));
        }
        deck.push_str("RS stack 0 1k\n.end\n");
        deck
    }
}

fn node<'a>(result: &'a rspice_core::engine::TransientResult, name: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} missing from {:?}", result.node_names));
    &result.voltages[index]
}

/// Run the deck and compare `multi`, `stack` and the closed form at every
/// accepted timepoint, of which there are at least a hundred.
fn assert_matches_series_sins(source: &Source<'_>, stop: f64) {
    let deck = source.deck();
    let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{deck}\n{error}"));
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, stop, stop / 200.0)
        .expect("transient");
    let (multi, stack) = (node(&result, "multi"), node(&result, "stack"));
    assert!(result.time.len() >= 100, "{} timepoints", result.time.len());
    let tolerance = RELATIVE * source.scale();
    for (index, &time) in result.time.iter().enumerate() {
        let expected = source.closed_form(time);
        assert!(
            (multi[index] - expected).abs() <= tolerance
                && (stack[index] - expected).abs() <= tolerance,
            "{deck}t = {time}: multi-tone {}, series SINs {}, closed form {expected}",
            multi[index],
            stack[index],
        );
    }
}

const TWO_TONES: &[Tone] = &[(0.1, 1e6, 0.0), (0.1, 1.01e6, 0.0)];

const FIVE_TONES: &[Tone] = &[
    (1.0, 1e6, 30.0),
    (0.5, 2.3e6, 45.0),
    (0.25, 3.7e6, 120.0),
    (0.125, 5.1e6, -60.0),
    (0.0625, 7.9e6, 10.0),
];

#[test]
fn two_tones_sum_like_two_series_sins() {
    assert_matches_series_sins(
        &Source {
            offset: 0.0,
            delay: 0.0,
            damping: 0.0,
            tones: TWO_TONES,
        },
        5e-6,
    );
}

#[test]
fn two_tones_with_delay_and_phase_sum_like_two_series_sins() {
    assert_matches_series_sins(
        &Source {
            offset: 0.25,
            delay: 1e-6,
            damping: 0.0,
            tones: &[(0.1, 1e6, 90.0), (0.2, 1.01e6, -45.0)],
        },
        5e-6,
    );
}

#[test]
fn five_tones_sum_like_five_series_sins() {
    let tones: Vec<Tone> = FIVE_TONES
        .iter()
        .map(|&(amplitude, frequency, _)| (amplitude, frequency, 0.0))
        .collect();
    assert_matches_series_sins(
        &Source {
            offset: 0.0,
            delay: 0.0,
            damping: 0.0,
            tones: &tones,
        },
        3e-6,
    );
}

#[test]
fn five_tones_with_delay_phase_and_damping_sum_like_five_series_sins() {
    assert_matches_series_sins(
        &Source {
            offset: 0.1,
            delay: 2e-6,
            damping: 2e5,
            tones: FIVE_TONES,
        },
        6e-6,
    );
}

#[test]
fn the_operating_point_holds_the_offset_plus_each_tone_at_its_phase() {
    let source = Source {
        offset: 0.1,
        delay: 2e-6,
        damping: 0.0,
        tones: FIVE_TONES,
    };
    let expected = source.closed_form(0.0);
    let value = op_voltage(&source.deck(), "multi");
    assert!(
        (value - expected).abs() <= RELATIVE * source.scale(),
        "{value} vs {expected}"
    );
    assert!((op_voltage(&source.deck(), "stack") - expected).abs() <= RELATIVE * source.scale());
}
