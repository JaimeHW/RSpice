//! The electronic load's sink laws.
//!
//! An electronic load sinks current from its positive terminal to its
//! negative one, set by its mode and its setpoint, and gives way as the
//! voltage across it, `v`, collapses, so a supply that is starting up is not
//! dragged below zero. Each law returns the current with its partials in `v`
//! and in the setpoint, so the load stamps a conductance in every analysis.
//!
//! - Constant current is the setpoint times LTspice's `load` factor, which is
//!   QSPICE's `Vsat=` factor: with `u = v / knee` it is 1 from `u = 1` up,
//!   `u(2 - u)` down to zero and the resistor `2u` below it.
//! - Constant power is LTspice's and QSPICE's `P=` source with its crossover
//!   at the knee: `P / v` where `|u| >= 1`, and `(P / knee)(3u - 2u|u|)`
//!   between, whose power `P(3u² - 2|u|³)` is the cubic both tools blend with.
//! - Constant resistance is `v / R` at every voltage, LTspice's `R=` load.
//! - Constant voltage is a shunt regulator, LTspice's idealized diode with its
//!   forward voltage at the setpoint: nothing below the setpoint, `x / slope`
//!   for an excess `x` above it, bent onto a current limit by a hyperbolic
//!   tangent when the load has one.
//!
//! Every law but the regulator's is continuous in value and slope at every
//! voltage, so Newton's method meets no corner; the regulator has LTspice's
//! corner where it starts to conduct. A load never gives out power: a
//! negative current or power setpoint sinks nothing, except under QSPICE's
//! `Vsat=`, which scales a current of either sign.
//!
//! A turn-on voltage holds the current, resistance and power laws off below
//! it and opens them over one knee above it with the cubic `3w² - 2w³`. A
//! current limit bends the resistance and power laws onto it by the same
//! hyperbolic tangent as the regulator's.

use crate::Value;

/// What the setpoint holds the load to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadMode {
    /// The setpoint is a current, in amperes.
    ConstantCurrent,
    /// The setpoint is a resistance, in ohms.
    ConstantResistance,
    /// The setpoint is a power, in watts.
    ConstantPower,
    /// The setpoint is a voltage, in volts, held by sinking current.
    ConstantVoltage,
}

/// How a constant-current load gives way below its knee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentKnee {
    /// LTspice's `load` flag: `u(2 - u)` to zero and `2u` below it, on a
    /// setpoint that never goes below zero.
    Load,
    /// QSPICE's `Vsat=`: the `load` factor on a setpoint of either sign.
    Saturation,
    /// QSPICE's `VSAT2=`: no current below zero, `u²/2` up to the knee and
    /// `1 - (2 - u)²/2` up to twice it, so the load neither gives out power
    /// nor conducts in reverse.
    SaturationNoReverse,
}

/// One load's law, apart from its setpoint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadLaw {
    pub mode: LoadMode,
    /// The voltage below which the current and power laws give way, and the
    /// width over which a turn-on voltage opens the load. Positive.
    pub knee: Value,
    /// How the constant-current law gives way.
    pub current_knee: CurrentKnee,
    /// The regulator's resistance above its setpoint. Positive.
    pub slope: Value,
    /// The current the resistance, power and voltage laws bend onto, when
    /// the load has one. Positive.
    pub current_limit: Option<Value>,
    /// The voltage the current, resistance and power laws stay off below,
    /// when the load has one.
    pub turn_on: Option<Value>,
}

/// What a load is doing at one bias.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadRegion {
    /// Holding its setpoint.
    Regulating,
    /// Giving way because the voltage across it has fallen below its knee,
    /// or opening between its turn-on voltage and one knee above it.
    BelowKnee,
    /// Bent onto its current limit.
    CurrentLimited,
    /// Held off below its turn-on voltage.
    BelowTurnOn,
    /// Sinking nothing: a regulator below its setpoint, or a current or
    /// power setpoint at or below zero.
    Off,
}

/// The current a load sinks at one bias and its partials.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sink {
    /// The current from the positive terminal to the negative one.
    pub current: Value,
    /// Its partial in the voltage across the load: the small-signal
    /// conductance.
    pub d_voltage: Value,
    /// Its partial in the setpoint.
    pub d_setpoint: Value,
}

impl Sink {
    const OFF: Self = Self {
        current: 0.0,
        d_voltage: 0.0,
        d_setpoint: 0.0,
    };

    fn scaled(self, gate: Value, d_gate: Value) -> Self {
        Self {
            current: self.current * gate,
            d_voltage: self.d_voltage * gate + self.current * d_gate,
            d_setpoint: self.d_setpoint * gate,
        }
    }
}

impl LoadLaw {
    /// The current the load sinks with `voltage` across it at `setpoint`.
    ///
    /// `latched` is whether a turn-on voltage has already let the load on and
    /// keeps it on, which the host decides from its accepted history; a load
    /// with no turn-on voltage ignores it.
    #[must_use]
    pub fn sink(&self, voltage: Value, setpoint: Value, latched: bool) -> Sink {
        let law = match self.mode {
            LoadMode::ConstantCurrent => self.constant_current(voltage, setpoint),
            LoadMode::ConstantResistance => self.limited(constant_resistance(voltage, setpoint)),
            LoadMode::ConstantPower => self.limited(self.constant_power(voltage, setpoint)),
            LoadMode::ConstantVoltage => return self.constant_voltage(voltage, setpoint),
        };
        match self.turn_on {
            Some(turn_on) if !latched => {
                let (gate, d_gate) = smoothstep((voltage - turn_on) / self.knee);
                law.scaled(gate, d_gate / self.knee)
            }
            _ => law,
        }
    }

    /// Whether the turn-on gate stands fully open at `voltage`: a latching
    /// load that reaches it stays on from then.
    #[must_use]
    pub fn turned_on(&self, voltage: Value) -> bool {
        self.turn_on
            .is_none_or(|turn_on| voltage >= turn_on + self.knee)
    }

    /// What the load is doing with `voltage` across it at `setpoint`, for an
    /// operating-point report. `latched` is as for [`Self::sink`].
    #[must_use]
    pub fn region(&self, voltage: Value, setpoint: Value, latched: bool) -> LoadRegion {
        let gated = self.mode != LoadMode::ConstantVoltage && !latched;
        if let Some(turn_on) = self.turn_on.filter(|_| gated) {
            if voltage <= turn_on {
                return LoadRegion::BelowTurnOn;
            }
            if voltage < turn_on + self.knee {
                return LoadRegion::BelowKnee;
            }
        }
        let limited = |current: Value| {
            self.current_limit
                .is_some_and(|limit| current.abs() >= limit)
        };
        let u = voltage / self.knee;
        match self.mode {
            LoadMode::ConstantCurrent => {
                let knee = match self.current_knee {
                    CurrentKnee::Saturation if setpoint != 0.0 => 1.0,
                    CurrentKnee::Load | CurrentKnee::Saturation if setpoint > 0.0 => 1.0,
                    CurrentKnee::SaturationNoReverse if setpoint > 0.0 => 2.0,
                    _ => return LoadRegion::Off,
                };
                if u < knee {
                    LoadRegion::BelowKnee
                } else {
                    LoadRegion::Regulating
                }
            }
            LoadMode::ConstantResistance if setpoint.is_nan() || setpoint <= 0.0 => LoadRegion::Off,
            LoadMode::ConstantResistance if limited(voltage / setpoint) => {
                LoadRegion::CurrentLimited
            }
            LoadMode::ConstantResistance => LoadRegion::Regulating,
            LoadMode::ConstantPower if setpoint <= 0.0 => LoadRegion::Off,
            LoadMode::ConstantPower if u.abs() < 1.0 => LoadRegion::BelowKnee,
            LoadMode::ConstantPower if limited(setpoint / voltage) => LoadRegion::CurrentLimited,
            LoadMode::ConstantPower => LoadRegion::Regulating,
            LoadMode::ConstantVoltage if voltage <= setpoint => LoadRegion::Off,
            LoadMode::ConstantVoltage if limited((voltage - setpoint) / self.slope) => {
                LoadRegion::CurrentLimited
            }
            LoadMode::ConstantVoltage => LoadRegion::Regulating,
        }
    }

    /// `sink` bent onto the current limit, when the load has one, by the
    /// hyperbolic tangent the regulator's limit bends with.
    fn limited(&self, sink: Sink) -> Sink {
        let Some(limit) = self.current_limit else {
            return sink;
        };
        let bent = (sink.current / limit).tanh();
        let slope = 1.0 - bent * bent;
        Sink {
            current: limit * bent,
            d_voltage: slope * sink.d_voltage,
            d_setpoint: slope * sink.d_setpoint,
        }
    }

    fn constant_current(&self, voltage: Value, setpoint: Value) -> Sink {
        let setpoint = match self.current_knee {
            CurrentKnee::Saturation => setpoint,
            CurrentKnee::Load | CurrentKnee::SaturationNoReverse if setpoint <= 0.0 => {
                return Sink::OFF;
            }
            CurrentKnee::Load | CurrentKnee::SaturationNoReverse => setpoint,
        };
        let u = voltage / self.knee;
        let (factor, d_factor) = match self.current_knee {
            CurrentKnee::Load | CurrentKnee::Saturation => load_factor(u),
            CurrentKnee::SaturationNoReverse => no_reverse_factor(u),
        };
        Sink {
            current: setpoint * factor,
            d_voltage: setpoint * d_factor / self.knee,
            d_setpoint: factor,
        }
    }

    fn constant_power(&self, voltage: Value, power: Value) -> Sink {
        if power <= 0.0 {
            return Sink::OFF;
        }
        let u = voltage / self.knee;
        if u.abs() >= 1.0 {
            return Sink {
                current: power / voltage,
                d_voltage: -power / (voltage * voltage),
                d_setpoint: 1.0 / voltage,
            };
        }
        let shape = u * (3.0 - 2.0 * u.abs());
        Sink {
            current: power / self.knee * shape,
            d_voltage: power / (self.knee * self.knee) * (3.0 - 4.0 * u.abs()),
            d_setpoint: shape / self.knee,
        }
    }

    fn constant_voltage(&self, voltage: Value, setpoint: Value) -> Sink {
        let excess = voltage - setpoint;
        if excess <= 0.0 {
            return Sink::OFF;
        }
        let linear = excess / self.slope;
        let (current, slope) = match self.current_limit {
            Some(limit) => {
                let bent = (linear / limit).tanh();
                (limit * bent, 1.0 - bent * bent)
            }
            None => (linear, 1.0),
        };
        let conductance = slope / self.slope;
        Sink {
            current,
            d_voltage: conductance,
            d_setpoint: -conductance,
        }
    }
}

fn constant_resistance(voltage: Value, resistance: Value) -> Sink {
    // A resistance waveform the card keeps above zero still reads zero
    // before the first solve sets the setpoint.
    if resistance.is_nan() || resistance <= 0.0 {
        return Sink::OFF;
    }
    Sink {
        current: voltage / resistance,
        d_voltage: 1.0 / resistance,
        d_setpoint: -voltage / (resistance * resistance),
    }
}

/// LTspice's `load` factor and its slope in `u`.
fn load_factor(u: Value) -> (Value, Value) {
    if u >= 1.0 {
        (1.0, 0.0)
    } else if u >= 0.0 {
        (u * (2.0 - u), 2.0 - 2.0 * u)
    } else {
        (2.0 * u, 2.0)
    }
}

/// QSPICE's `VSAT2=` factor and its slope in `u`.
fn no_reverse_factor(u: Value) -> (Value, Value) {
    if u <= 0.0 {
        (0.0, 0.0)
    } else if u <= 1.0 {
        (0.5 * u * u, u)
    } else if u < 2.0 {
        let rest = 2.0 - u;
        (1.0 - 0.5 * rest * rest, rest)
    } else {
        (1.0, 0.0)
    }
}

/// `3w² - 2w³` held at 0 below zero and 1 above one, and its slope.
fn smoothstep(w: Value) -> (Value, Value) {
    if w <= 0.0 {
        (0.0, 0.0)
    } else if w >= 1.0 {
        (1.0, 0.0)
    } else {
        (w * w * (3.0 - 2.0 * w), 6.0 * w * (1.0 - w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn law(mode: LoadMode, knee: Value) -> LoadLaw {
        LoadLaw {
            mode,
            knee,
            current_knee: CurrentKnee::Load,
            slope: 1e-3,
            current_limit: None,
            turn_on: None,
        }
    }

    fn close(found: Value, expected: Value) -> bool {
        (found - expected).abs() <= 1e-9 * expected.abs().max(1.0)
    }

    #[test]
    fn each_region_names_the_law_in_force() {
        use LoadRegion::{BelowKnee, BelowTurnOn, CurrentLimited, Off, Regulating};
        let gated = LoadLaw {
            turn_on: Some(3.0),
            ..law(LoadMode::ConstantCurrent, 0.5)
        };
        let limited = |mode| LoadLaw {
            current_limit: Some(1.0),
            ..law(mode, 0.5)
        };
        for (load, voltage, setpoint, latched, region) in [
            (
                law(LoadMode::ConstantCurrent, 0.5),
                4.0,
                1.0,
                false,
                Regulating,
            ),
            (
                law(LoadMode::ConstantCurrent, 0.5),
                0.4,
                1.0,
                false,
                BelowKnee,
            ),
            (law(LoadMode::ConstantCurrent, 0.5), 4.0, -1.0, false, Off),
            (gated, 2.0, 1.0, false, BelowTurnOn),
            (gated, 3.2, 1.0, false, BelowKnee),
            (gated, 2.0, 1.0, true, Regulating),
            (
                limited(LoadMode::ConstantResistance),
                4.0,
                2.0,
                false,
                CurrentLimited,
            ),
            (
                limited(LoadMode::ConstantResistance),
                1.0,
                2.0,
                false,
                Regulating,
            ),
            (
                limited(LoadMode::ConstantPower),
                4.0,
                8.0,
                false,
                CurrentLimited,
            ),
            (
                limited(LoadMode::ConstantPower),
                4.0,
                2.0,
                false,
                Regulating,
            ),
            (limited(LoadMode::ConstantPower), 0.2, 2.0, false, BelowKnee),
            (
                limited(LoadMode::ConstantVoltage),
                5.0001,
                5.0,
                false,
                Regulating,
            ),
            (
                limited(LoadMode::ConstantVoltage),
                5.01,
                5.0,
                false,
                CurrentLimited,
            ),
            (limited(LoadMode::ConstantVoltage), 4.0, 5.0, false, Off),
        ] {
            assert_eq!(
                load.region(voltage, setpoint, latched),
                region,
                "{:?} at {voltage} V, setpoint {setpoint}, latched {latched}",
                load.mode
            );
        }
    }

    /// LTspice 26.1.1's `I n 0 2 load` and QSPICE's `I n 0 2 Vsat=0.5`, read
    /// off a DC sweep of the voltage across them.
    #[test]
    fn constant_current_follows_ltspices_load_and_qspices_vsat() {
        let load = law(LoadMode::ConstantCurrent, 0.5);
        for (voltage, current) in [
            (-1.0, -8.0),
            (-0.1, -0.8),
            (0.0, 0.0),
            (0.1, 0.72),
            (0.3, 1.68),
            (0.4, 1.92),
            (0.5, 2.0),
            (3.0, 2.0),
        ] {
            let found = load.sink(voltage, 2.0, false).current;
            assert!(
                close(found, current),
                "{voltage} V: {found} A, not {current}"
            );
        }
        // LTspice sinks nothing for a negative current; QSPICE scales it.
        assert_eq!(load.sink(1.0, -2.0, false).current, 0.0);
        let vsat = LoadLaw {
            current_knee: CurrentKnee::Saturation,
            ..load
        };
        assert!(close(vsat.sink(0.1, -2.0, false).current, -0.72));
    }

    /// QSPICE's `I n 0 2 VSAT2=0.5` over the same sweep.
    #[test]
    fn qspices_vsat2_neither_gives_out_power_nor_conducts_in_reverse() {
        let load = LoadLaw {
            current_knee: CurrentKnee::SaturationNoReverse,
            ..law(LoadMode::ConstantCurrent, 0.5)
        };
        for (voltage, current) in [
            (-1.0, 0.0),
            (0.1, 0.04),
            (0.3, 0.36),
            (0.5, 1.0),
            (0.6, 1.36),
            (0.9, 1.96),
            (1.0, 2.0),
            (3.0, 2.0),
        ] {
            let found = load.sink(voltage, 2.0, false).current;
            assert!(
                close(found, current),
                "{voltage} V: {found} A, not {current}"
            );
        }
    }

    /// LTspice's `B n 0 P=10 vprx=1` and QSPICE's `B n 0 P=10`, whose
    /// crossover defaults to 1 V.
    #[test]
    fn constant_power_follows_the_p_source_of_both_tools() {
        let load = law(LoadMode::ConstantPower, 1.0);
        for (voltage, current) in [
            (-1.0, -10.0),
            (-0.4, -8.8),
            (0.0, 0.0),
            (0.1, 2.8),
            (0.5, 10.0),
            (0.7, 11.2),
            (1.0, 10.0),
            (2.0, 5.0),
            (2.5, 4.0),
        ] {
            let found = load.sink(voltage, 10.0, false).current;
            assert!(
                close(found, current),
                "{voltage} V: {found} A, not {current}"
            );
        }
        assert_eq!(load.sink(5.0, -10.0, false).current, 0.0);
    }

    #[test]
    fn constant_resistance_is_a_resistor_at_every_voltage() {
        let load = law(LoadMode::ConstantResistance, 0.5);
        for voltage in [-3.0, -0.2, 0.0, 0.2, 12.0] {
            assert!(close(load.sink(voltage, 5.0, false).current, voltage / 5.0));
        }
    }

    /// A current limit bends the resistance and power laws onto it: well
    /// under it they are unchanged, and no voltage takes them past it.
    #[test]
    fn a_current_limit_bends_the_resistance_and_power_laws_onto_it() {
        // A setpoint that sinks a tenth of an ampere or so at 12 V, and one
        // that would sink far past the limit at low voltage.
        for (mode, light, heavy) in [
            (LoadMode::ConstantResistance, 100.0, 0.5),
            (LoadMode::ConstantPower, 2.0, 20.0),
        ] {
            let load = LoadLaw {
                current_limit: Some(3.0),
                ..law(mode, 1.0)
            };
            let free = law(mode, 1.0);
            let small = free.sink(12.0, light, false).current;
            let found = load.sink(12.0, light, false).current;
            assert!(
                (found - small).abs() <= 0.02 * small,
                "{mode:?}: {found} against {small}"
            );
            for step in -500..=500 {
                let voltage = Value::from(step) * 0.02;
                let current = load.sink(voltage, heavy, false).current;
                assert!(
                    current.abs() < 3.0,
                    "{mode:?} passes its limit at {voltage} V"
                );
            }
        }
    }

    #[test]
    fn constant_voltage_sinks_only_above_its_setpoint_and_bends_onto_its_limit() {
        let load = LoadLaw {
            current_limit: Some(3.0),
            ..law(LoadMode::ConstantVoltage, 0.5)
        };
        assert_eq!(load.sink(4.79, 4.8, false).current, 0.0);
        // A millivolt over the setpoint through a milliohm is an ampere, bent
        // by tanh(1/3).
        let found = load.sink(4.801, 4.8, false).current;
        assert!(close(found, 3.0 * (1.0_f64 / 3.0).tanh()), "{found}");
        assert!(close(load.sink(6.0, 4.8, false).current, 3.0));
        let unlimited = law(LoadMode::ConstantVoltage, 0.5);
        assert!(close(unlimited.sink(4.802, 4.8, false).current, 2.0));
    }

    #[test]
    fn a_turn_on_voltage_holds_the_load_off_below_it_until_it_latches() {
        let load = LoadLaw {
            turn_on: Some(3.0),
            ..law(LoadMode::ConstantCurrent, 0.5)
        };
        assert_eq!(load.sink(2.9, 2.0, false).current, 0.0);
        assert!(close(load.sink(3.25, 2.0, false).current, 1.0));
        assert!(close(load.sink(3.5, 2.0, false).current, 2.0));
        assert!(!load.turned_on(3.4));
        assert!(load.turned_on(3.5));
        // Latched, it gives way only at its knee, like a load with no
        // turn-on voltage.
        assert!(close(load.sink(2.9, 2.0, true).current, 2.0));
        assert!(close(load.sink(0.25, 2.0, true).current, 1.5));
    }

    /// No law gives out power at any voltage for a setpoint of zero or more.
    #[test]
    fn a_load_never_gives_out_power() {
        for mode in [
            LoadMode::ConstantCurrent,
            LoadMode::ConstantResistance,
            LoadMode::ConstantPower,
            LoadMode::ConstantVoltage,
        ] {
            let load = law(mode, 0.5);
            for step in -400..=400 {
                let voltage = Value::from(step) * 0.01;
                let setpoint = if mode == LoadMode::ConstantVoltage {
                    1.0
                } else {
                    2.0
                };
                let sink = load.sink(voltage, setpoint, false);
                assert!(
                    sink.current * voltage >= 0.0,
                    "{mode:?} gives out power at {voltage} V"
                );
            }
        }
    }

    /// Each partial matches a central difference of the current, on both
    /// sides of every join, so the joins are continuous in slope.
    #[test]
    fn the_partials_are_the_slopes_of_the_current() {
        let laws = [
            law(LoadMode::ConstantCurrent, 0.5),
            LoadLaw {
                current_knee: CurrentKnee::SaturationNoReverse,
                ..law(LoadMode::ConstantCurrent, 0.5)
            },
            law(LoadMode::ConstantResistance, 0.5),
            law(LoadMode::ConstantPower, 1.0),
            LoadLaw {
                current_limit: Some(3.0),
                ..law(LoadMode::ConstantVoltage, 0.5)
            },
            LoadLaw {
                turn_on: Some(2.0),
                ..law(LoadMode::ConstantPower, 1.0)
            },
            LoadLaw {
                current_limit: Some(3.0),
                ..law(LoadMode::ConstantResistance, 0.5)
            },
            LoadLaw {
                current_limit: Some(3.0),
                ..law(LoadMode::ConstantPower, 1.0)
            },
        ];
        let h = 1e-6;
        for load in laws {
            let setpoint = if load.mode == LoadMode::ConstantVoltage {
                4.8
            } else {
                2.0
            };
            for step in -300..=700 {
                // Off the joins themselves, where a difference straddles them.
                let voltage = Value::from(step) * 0.01 + 0.003;
                let sink = load.sink(voltage, setpoint, false);
                let dv = (load.sink(voltage + h, setpoint, false).current
                    - load.sink(voltage - h, setpoint, false).current)
                    / (2.0 * h);
                let ds = (load.sink(voltage, setpoint + h, false).current
                    - load.sink(voltage, setpoint - h, false).current)
                    / (2.0 * h);
                let scale = sink.d_voltage.abs().max(1.0);
                assert!(
                    (sink.d_voltage - dv).abs() <= 1e-4 * scale,
                    "{:?} at {voltage} V: d/dv {} against {dv}",
                    load.mode,
                    sink.d_voltage
                );
                assert!(
                    (sink.d_setpoint - ds).abs() <= 1e-4 * sink.d_setpoint.abs().max(1.0),
                    "{:?} at {voltage} V: d/dset {} against {ds}",
                    load.mode,
                    sink.d_setpoint
                );
            }
        }
        // The slope is continuous across each join of the smooth laws.
        for (load, joins) in [
            (law(LoadMode::ConstantCurrent, 0.5), vec![0.0, 0.5]),
            (law(LoadMode::ConstantPower, 1.0), vec![-1.0, 0.0, 1.0]),
            (
                LoadLaw {
                    current_knee: CurrentKnee::SaturationNoReverse,
                    ..law(LoadMode::ConstantCurrent, 0.5)
                },
                vec![0.0, 0.5, 1.0],
            ),
        ] {
            for join in joins {
                let below = load.sink(join - 1e-9, 2.0, false).d_voltage;
                let above = load.sink(join + 1e-9, 2.0, false).d_voltage;
                assert!(
                    (below - above).abs() <= 1e-6 * below.abs().max(1.0),
                    "{:?} bends at {join} V: {below} then {above}",
                    load.mode
                );
            }
        }
    }
}
