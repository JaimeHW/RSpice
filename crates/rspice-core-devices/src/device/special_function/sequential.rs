//! Flip-flops and the two-phase counter.
//!
//! Inputs read as logic levels against `Ref`, as a gate's do, and the outputs
//! are a gate's output stage. DFLOP (D 1, CLK 3, PRE 4, CLR 5) takes D on each
//! rising clock edge; while PRE or CLR is high it holds Q high or low, CLR
//! first. An unused D reads high. SRFLOP (S 1, R 2) is a latch: R holds Q low,
//! else S holds it high. COUNTER counts rising edges of CLK (1) modulo
//! `cycles`, and holds the count at zero while RST (2) is high. Its `Phi1`
//! output (terminal 7) is high for the first `duty·cycles` counts of each
//! period and `Phi2` (terminal 6) for as many counts half a period later.
//! Terminals without a function are ignored.
//!
//! A flip-flop starts low, or high given `IC` above 0.5, and a counter at
//! zero, and neither changes state in the operating point: the first time
//! step applies the inputs. The counter switches its phases on the clock edge
//! whatever `Td` says, and takes no `IC`.
//!
//! DFF, JKFF and TFF are RSpice's own: the functional library's D, JK and T
//! flip-flops, which LTspice does not have. Each reads its data input (D, J
//! or T) on terminal 1, K on 2, CLK on 3, PRE on 4 and CLR on 5. On a rising
//! clock edge DFF takes D; JKFF toggles with J and K both high, sets with J
//! alone, resets with K alone and holds with neither; TFF toggles with T high
//! and holds with it low. While CLR is active Q is cleared, else while PRE is
//! it is set, as DFLOP's are; while both are, Q and `_Q` are both high, as a
//! 74HC74's are, and Q is left low. PRE and CLR are read as
//! `(2·Pclevel − 1)·V + 2·Ref·(1 − Pclevel)` against `Ref`: active at or above
//! it with `Pclevel=1` and at or below it with `Pclevel=0`. In the operating
//! point Q and `_Q` hold the state `IC` names whatever PRE and CLR say.
//!
//! JKFF and TFF take their next state from a latch that follows their outputs
//! while CLK is low and holds while it is high, as a master-slave flip-flop's
//! input gates read its outputs: it reads an output high from the middle of
//! its swing, and with `_Q` too (Q low first), so a clock edge that comes
//! before an edge of the outputs has crossed the middle takes the state from
//! before it. With both outputs high it holds. It starts in the state `IC`
//! names.
//!
//! An input of these three tied to the common reads as fixed: D and J high,
//! K, T and CLK low, and PRE and CLR as 0 V.

use super::logic::OutputStage;
use super::{InstanceParams, SpecialFunctionError, require};
use crate::Value;

/// Which sequential device, with the counter's period and phase width in
/// counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum SequentialFunction {
    DFlop,
    SrFlop,
    Counter {
        cycles: u32,
        high: u32,
    },
    /// One of RSpice's own flip-flops: DFF, JKFF or TFF.
    Clocked(ClockedFlipFlop),
}

/// What one of RSpice's own flip-flops takes on a rising clock edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum ClockedFlipFlop {
    /// DFF: D.
    D,
    /// JKFF: Q toggled with J and K both high, set with J alone and reset
    /// with K alone.
    Jk,
    /// TFF: Q toggled with T high.
    T,
}

/// The bit of a JKFF's or TFF's state that holds its latch; bit 0 holds Q.
const LATCH: u32 = 2;

/// A DFLOP, SRFLOP, COUNTER, DFF, JKFF or TFF.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct Sequential {
    pub function: SequentialFunction,
    /// Input threshold above the common.
    pub reference: Value,
    pub stage: OutputStage,
    /// The level a DFF's, JKFF's or TFF's PRE and CLR act at, `Pclevel`: 1
    /// high and 0 low. Every other device reads none.
    pub preset_clear_level: Value,
}

impl Sequential {
    /// The device named `device`: LTspice's `DFLOP`, `SRFLOP` or `COUNTER`,
    /// or RSpice's `DFF`, `JKFF` or `TFF`.
    #[doc(hidden)]
    pub fn from_params(
        device: &'static str,
        params: &[(String, Value)],
    ) -> Result<Self, SpecialFunctionError> {
        let mut p = InstanceParams::new(device, params);
        let mut stage = OutputStage::read(&mut p)?;
        let reference = p.or("REF", 0.5 * (stage.vhigh + stage.vlow))?;
        let function = match device {
            "DFLOP" => SequentialFunction::DFlop,
            "SRFLOP" => SequentialFunction::SrFlop,
            "COUNTER" => {
                let cycles = p
                    .get("CYCLES")?
                    .ok_or_else(|| SpecialFunctionError::new("COUNTER needs a value of cycles"))?;
                require(cycles >= 0.0, || {
                    format!("COUNTER cycles must not be negative ({cycles})")
                })?;
                require(cycles < Value::from(u32::MAX), || {
                    format!("COUNTER cycles is too large ({cycles})")
                })?;
                // A count runs to the nearest whole number of cycles, and a
                // phase lasts the nearest whole number of counts to
                // `duty·cycles`, or half the period rounded down.
                let cycles = (cycles + 0.5).floor() as u32;
                let high = match p.get("DUTY")? {
                    Some(duty) => (duty * Value::from(cycles) + 0.5)
                        .floor()
                        .clamp(0.0, cycles.into()) as u32,
                    None => cycles / 2,
                };
                require(stage.initial.is_none(), || {
                    "COUNTER does not define parameter IC".to_string()
                })?;
                stage.delay = 0.0;
                SequentialFunction::Counter { cycles, high }
            }
            "DFF" => SequentialFunction::Clocked(ClockedFlipFlop::D),
            "JKFF" => SequentialFunction::Clocked(ClockedFlipFlop::Jk),
            "TFF" => SequentialFunction::Clocked(ClockedFlipFlop::T),
            other => {
                return Err(SpecialFunctionError::new(format!(
                    "{other} is not a sequential special function"
                )));
            }
        };
        // LTspice's devices take a Schmitt trigger's trip points and read
        // neither; RSpice's own take no parameter they do not read.
        let preset_clear_level = if matches!(function, SequentialFunction::Clocked(_)) {
            p.or("PCLEVEL", 1.0)?
        } else {
            p.schmitt_trip_points()?;
            1.0
        };
        p.finish()?;
        Ok(Self {
            function,
            reference,
            stage,
            preset_clear_level,
        })
    }

    /// What a DFF's, JKFF's or TFF's PRE or CLR at `voltage` above the common
    /// reads as against `Ref`.
    #[doc(hidden)]
    pub fn preset_clear(&self, voltage: Value) -> Value {
        let level = self.preset_clear_level;
        (2.0 * level - 1.0) * voltage + 2.0 * self.reference * (1.0 - level)
    }

    /// The level an unused input on terminal `pin` reads at.
    fn tied_level(&self, pin: usize) -> bool {
        match self.function {
            SequentialFunction::DFlop => pin == 1,
            SequentialFunction::Clocked(kind) => match pin {
                1 => kind != ClockedFlipFlop::T,
                4 | 5 => self.preset_clear(0.0) >= self.reference,
                _ => false,
            },
            SequentialFunction::SrFlop | SequentialFunction::Counter { .. } => false,
        }
    }

    /// The level of terminal `pin` among `levels`, each a logic level or
    /// `None` for an unused terminal.
    fn level(&self, levels: [Option<bool>; 5], pin: usize) -> bool {
        levels[pin - 1].unwrap_or_else(|| self.tied_level(pin))
    }

    /// The state the device holds through the operating point: a flip-flop's
    /// Q (and a JKFF's or TFF's latch) as `IC` names, and a counter's count
    /// 0, since a counter takes no `IC`.
    #[doc(hidden)]
    pub fn initial_state(&self) -> u32 {
        let q = u32::from(self.stage.initial == Some(true));
        match self.function {
            SequentialFunction::Clocked(ClockedFlipFlop::Jk | ClockedFlipFlop::T) => {
                q | (q * LATCH)
            }
            _ => q,
        }
    }

    /// The state after the inputs on terminals 1 to 5 move from `before` to
    /// `now`, each a logic level or `None` for an unused terminal. A
    /// flip-flop's state is Q (0 or 1), with a JKFF's or TFF's latch in
    /// [`LATCH`], which [`Self::latch`] moves; a counter's its count.
    #[doc(hidden)]
    pub fn next(&self, state: u32, before: [Option<bool>; 5], now: [Option<bool>; 5]) -> u32 {
        let level = |levels: [Option<bool>; 5], pin: usize| self.level(levels, pin);
        let rising = |pin: usize| !level(before, pin) && level(now, pin);
        match self.function {
            SequentialFunction::DFlop => {
                if level(now, 5) {
                    0
                } else if level(now, 4) {
                    1
                } else if rising(3) {
                    u32::from(level(now, 1))
                } else {
                    state
                }
            }
            SequentialFunction::SrFlop => {
                if level(now, 2) {
                    0
                } else if level(now, 1) {
                    1
                } else {
                    state
                }
            }
            SequentialFunction::Counter { cycles, .. } => {
                if level(now, 2) || cycles == 0 {
                    0
                } else if rising(1) {
                    (state + 1) % cycles
                } else {
                    state
                }
            }
            SequentialFunction::Clocked(kind) => {
                let latched = state & LATCH != 0;
                let q = if level(now, 5) {
                    false
                } else if level(now, 4) {
                    true
                } else if rising(3) {
                    match kind {
                        ClockedFlipFlop::D => level(now, 1),
                        ClockedFlipFlop::Jk if latched => !level(now, 2),
                        ClockedFlipFlop::Jk => level(now, 1),
                        ClockedFlipFlop::T => level(now, 1) != latched,
                    }
                } else {
                    state & 1 != 0
                };
                u32::from(q) | (state & LATCH)
            }
        }
    }

    /// A JKFF's or TFF's state with its latch moved by the inputs `now` and
    /// whether Q and `_Q` are past the middle of their swing toward high:
    /// while CLK is low it reads Q low, else `_Q` low, else holds. Any other
    /// device's state is unchanged.
    #[doc(hidden)]
    pub fn latch(&self, state: u32, now: [Option<bool>; 5], q: bool, qb: bool) -> u32 {
        if !self.latch_follows(now) {
            state
        } else if !q {
            state & !LATCH
        } else if !qb {
            state | LATCH
        } else {
            state
        }
    }

    /// Whether the device keeps a latch: a JKFF or TFF does, no other.
    #[doc(hidden)]
    pub fn has_latch(&self) -> bool {
        matches!(
            self.function,
            SequentialFunction::Clocked(ClockedFlipFlop::Jk | ClockedFlipFlop::T)
        )
    }

    /// Whether a JKFF's or TFF's latch follows Q and `_Q` at the inputs
    /// `now`, its clock low.
    #[doc(hidden)]
    pub fn latch_follows(&self, now: [Option<bool>; 5]) -> bool {
        self.has_latch() && !self.level(now, 3)
    }

    /// Whether a DFF's, JKFF's or TFF's PRE and CLR are both active among
    /// `levels`, which drives Q and `_Q` both high whatever its state says.
    /// No other device has it.
    #[doc(hidden)]
    pub fn both_active(&self, levels: [Option<bool>; 5]) -> bool {
        matches!(self.function, SequentialFunction::Clocked(_))
            && self.level(levels, 4)
            && self.level(levels, 5)
    }

    /// The levels of `Q` (terminal 7) and `_Q` (terminal 6) in `state`; a
    /// counter's `Phi1` and `Phi2`.
    #[doc(hidden)]
    pub fn outputs(&self, state: u32) -> (bool, bool) {
        match self.function {
            SequentialFunction::DFlop | SequentialFunction::SrFlop => (state == 1, state != 1),
            SequentialFunction::Clocked(_) => (state & 1 != 0, state & 1 == 0),
            SequentialFunction::Counter { cycles, high } => {
                let shift = cycles / 2;
                let phi2 = cycles > 0 && (state + cycles - shift) % cycles < high;
                (state < high, phi2)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter(cycles: Value, duty: Option<Value>) -> Sequential {
        let mut params = vec![("CYCLES".to_string(), cycles)];
        params.extend(duty.map(|duty| ("DUTY".to_string(), duty)));
        Sequential::from_params("COUNTER", &params).unwrap()
    }

    /// Each output's level over one period of counts, as `1`s and `0`s.
    fn phases(counter: &Sequential) -> (String, String) {
        let SequentialFunction::Counter { cycles, .. } = counter.function else {
            unreachable!()
        };
        let (mut phi1, mut phi2) = (String::new(), String::new());
        for count in 0..cycles.max(1) {
            let (a, b) = counter.outputs(count);
            phi1.push(if a { '1' } else { '0' });
            phi2.push(if b { '1' } else { '0' });
        }
        (phi1, phi2)
    }

    #[test]
    fn counter_phases_follow_ltspice() {
        // LTspice 26.1.1 batch, sampled after each rising clock edge.
        let cases = [
            (3.0, None, "100", "010"),
            (4.0, None, "1100", "0011"),
            (7.0, None, "1110000", "0001110"),
            (7.0, Some(0.5), "1111000", "0001111"),
            (4.0, Some(0.25), "1000", "0010"),
            (4.0, Some(0.75), "1110", "1011"),
            (5.0, Some(0.1), "10000", "00100"),
            (6.0, Some(0.25), "110000", "000110"),
            (8.0, Some(0.6), "11111000", "10001111"),
            (2.5, None, "100", "010"),
            (2.4, Some(0.5), "10", "01"),
            (1.0, None, "0", "0"),
            (1.0, Some(0.5), "1", "1"),
            (0.0, None, "0", "0"),
        ];
        for (cycles, duty, phi1, phi2) in cases {
            let phases = phases(&counter(cycles, duty));
            assert_eq!(
                phases,
                (phi1.into(), phi2.into()),
                "cycles={cycles} duty={duty:?}"
            );
        }
    }

    #[test]
    fn counter_counts_rising_edges_until_reset() {
        let counter = counter(4.0, None);
        let low = [Some(false), Some(false), None, None, None];
        let high = [Some(true), Some(false), None, None, None];
        assert_eq!(counter.next(3, low, high), 0);
        assert_eq!(counter.next(1, high, low), 1);
        let reset = [Some(true), Some(true), None, None, None];
        assert_eq!(counter.next(2, low, reset), 0);
    }

    #[test]
    fn flip_flops_give_clear_and_reset_priority() {
        let dflop = Sequential::from_params("DFLOP", &[]).unwrap();
        let levels = |d, clk, pre, clr| [Some(d), None, Some(clk), Some(pre), Some(clr)];
        // A rising clock takes D; a falling one does not.
        assert_eq!(
            dflop.next(
                0,
                levels(true, false, false, false),
                levels(true, true, false, false)
            ),
            1
        );
        assert_eq!(
            dflop.next(
                1,
                levels(false, true, false, false),
                levels(false, false, false, false)
            ),
            1
        );
        // CLR wins over PRE and the clock.
        assert_eq!(
            dflop.next(
                1,
                levels(true, false, true, false),
                levels(true, true, true, true)
            ),
            0
        );
        // An unused D reads high.
        let unused_d = |clk| [None, None, Some(clk), None, None];
        assert_eq!(dflop.next(0, unused_d(false), unused_d(true)), 1);

        let srflop = Sequential::from_params("SRFLOP", &[]).unwrap();
        let sr = |s, r| [Some(s), Some(r), None, None, None];
        assert_eq!(srflop.next(1, sr(false, false), sr(true, true)), 0);
        assert_eq!(srflop.next(0, sr(true, true), sr(true, false)), 1);
        assert_eq!(srflop.outputs(1), (true, false));
    }

    #[test]
    fn counter_requires_cycles() {
        assert!(Sequential::from_params("COUNTER", &[]).is_err());
        assert!(Sequential::from_params("COUNTER", &[("CYCLES".to_string(), -1.0)]).is_err());
    }

    fn clocked(device: &'static str, params: &[(&str, Value)]) -> Sequential {
        let params = params
            .iter()
            .map(|(name, value)| (name.to_string(), *value))
            .collect::<Vec<_>>();
        Sequential::from_params(device, &params).unwrap()
    }

    /// Terminals 1 to 5 of a DFF, JKFF or TFF at these levels.
    fn pins(data: bool, k: bool, clk: bool, pre: bool, clr: bool) -> [Option<bool>; 5] {
        [Some(data), Some(k), Some(clk), Some(pre), Some(clr)]
    }

    /// Q after a rising clock edge from `state` with the data input and K at
    /// these levels and PRE and CLR inactive.
    fn clocked_next(device: &Sequential, state: u32, data: bool, k: bool) -> bool {
        let before = pins(data, k, false, false, false);
        let now = pins(data, k, true, false, false);
        device.next(state, before, now) & 1 == 1
    }

    #[test]
    fn rspice_flip_flops_take_every_row_of_their_next_state_tables() {
        let dff = clocked("DFF", &[]);
        let jkff = clocked("JKFF", &[]);
        let tff = clocked("TFF", &[]);
        for q in [false, true] {
            // The latch holds the state the edge reads, as it does once the
            // outputs have settled.
            let state = u32::from(q) * 3;
            for data in [false, true] {
                assert_eq!(clocked_next(&dff, u32::from(q), data, false), data);
                assert_eq!(clocked_next(&tff, state, data, false), q != data);
                for k in [false, true] {
                    let expected = match (data, k) {
                        (false, false) => q,
                        (true, false) => true,
                        (false, true) => false,
                        (true, true) => !q,
                    };
                    assert_eq!(
                        clocked_next(&jkff, state, data, k),
                        expected,
                        "{data} {k} {q}"
                    );
                }
            }
        }
        // No edge, no change, whatever the data says; the latch is kept.
        let held = pins(true, true, true, false, false);
        assert_eq!(tff.next(2, held, held), 2);
        assert_eq!(dff.next(0, held, held), 0);
    }

    #[test]
    fn rspice_flip_flops_take_the_state_their_latch_holds() {
        // Q is high but the latch still holds low, as when the edge comes
        // before Q's rise has crossed the middle: the edge toggles from low.
        let tff = clocked("TFF", &[]);
        assert!(clocked_next(&tff, 1, true, false));
        let jkff = clocked("JKFF", &[]);
        assert!(clocked_next(&jkff, 1, true, true));
        // The latch follows the outputs while CLK is low: Q low first, then
        // QB low, and with both high it holds.
        let low = pins(false, false, false, false, false);
        let high = pins(false, false, true, false, false);
        assert_eq!(tff.latch(1, low, true, false), 3);
        assert_eq!(tff.latch(3, low, false, true), 1);
        assert_eq!(tff.latch(3, low, false, false), 1);
        assert_eq!(tff.latch(1, low, true, true), 1);
        assert_eq!(tff.latch(3, low, true, true), 3);
        assert_eq!(tff.latch(1, high, true, false), 1);
        // A D flip-flop has none.
        let dff = clocked("DFF", &[]);
        assert_eq!(dff.latch(1, low, true, false), 1);
    }

    #[test]
    fn rspice_flip_flops_clear_first_and_drive_both_outputs_with_both_pins_active() {
        for device in ["DFF", "JKFF", "TFF"] {
            let device = clocked(device, &[]);
            let rising = |pre, clr, state| {
                device.next(
                    state,
                    pins(true, true, false, pre, clr),
                    pins(true, true, true, pre, clr),
                ) & 1
            };
            assert_eq!(rising(false, true, 1), 0);
            assert_eq!(rising(true, false, 0), 1);
            assert_eq!(rising(true, true, 1), 0);
            assert!(device.both_active(pins(false, false, false, true, true)));
            assert!(!device.both_active(pins(false, false, false, true, false)));
            assert_eq!(device.outputs(1), (true, false));
            assert_eq!(device.outputs(2), (false, true));
        }
        let dflop = Sequential::from_params("DFLOP", &[]).unwrap();
        assert!(!dflop.both_active(pins(false, false, false, true, true)));
    }

    #[test]
    fn rspice_flip_flop_preset_and_clear_read_reflected_at_pclevel_zero() {
        let high = clocked("DFF", &[("VHIGH", 3.3), ("REF", 1.2)]);
        let low = clocked("DFF", &[("VHIGH", 3.3), ("REF", 1.2), ("PCLEVEL", 0.0)]);
        assert_eq!(high.preset_clear(3.3), 3.3);
        assert_eq!(low.preset_clear(0.0), 2.4);
        assert!(low.preset_clear(3.3) < 1.2);
        // Tied to the common, PRE and CLR read 0 V: inactive when active
        // high, active when active low.
        let tied = [None; 5];
        assert!(!high.both_active(tied));
        assert!(low.both_active(tied));
        // Tied D and J read high, K, T and CLK low.
        let dff = clocked("DFF", &[]);
        let jkff = clocked("JKFF", &[]);
        let tff = clocked("TFF", &[]);
        let clock = |clk| [None, None, Some(clk), Some(false), Some(false)];
        assert_eq!(dff.next(0, clock(false), clock(true)), 1);
        assert_eq!(jkff.next(0, clock(false), clock(true)), 1);
        assert_eq!(jkff.next(3, clock(false), clock(true)), 3);
        assert_eq!(tff.next(3, clock(false), clock(true)), 3);
        assert_eq!(dff.next(0, tied, tied), 0);
    }

    #[test]
    fn rspice_flip_flops_start_in_their_initial_state() {
        assert_eq!(clocked("DFF", &[("IC", 1.0)]).initial_state(), 1);
        assert_eq!(clocked("JKFF", &[("IC", 1.0)]).initial_state(), 3);
        assert_eq!(clocked("TFF", &[]).initial_state(), 0);
        assert!(Sequential::from_params("DFLOP", &[("PCLEVEL".to_string(), 0.0)]).is_err());
        assert!(Sequential::from_params("DFF", &[("VT".to_string(), 1.0)]).is_err());
    }
}
