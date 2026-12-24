//! Switch Device Models
//!
//! Implements voltage-controlled and current-controlled switches.
//!
//! # SPICE Syntax
//! ```text
//! S<name> n+ n- nc+ nc- <model>     ; Voltage-controlled switch
//! W<name> n+ n- Vname <model>        ; Current-controlled switch
//! .MODEL <mname> VSWITCH [params]
//! .MODEL <mname> ISWITCH [params]
//! ```
//!
//! # Model Parameters
//! ## VSWITCH (Voltage-controlled)
//! | Parameter | Description | Default |
//! |-----------|-------------|---------|
//! | VT | Threshold voltage | 0.0V |
//! | VH | Hysteresis voltage | 0.0V |
//! | RON | On resistance | 1Ω |
//! | ROFF | Off resistance | dialect (below) |
//!
//! ## ISWITCH (Current-controlled)
//! | Parameter | Description | Default |
//! |-----------|-------------|---------|
//! | IT | Threshold current | 0.0A |
//! | IH | Hysteresis current | 0.0A |
//! | RON | On resistance | 1Ω |
//! | ROFF | Off resistance | dialect (below) |
//!
//! A card that names no `ROFF` takes its dialect's default when the circuit
//! is built: 1/GMIN for a SPICE3 `SW`/`CSW` card under ngspice and the native
//! dialect, 1 MΩ under Xyce, and ngspice's PSpice translation for a
//! `VSWITCH`/`ISWITCH` card (see the builder's
//! `insert_default_switch_off_resistance`).
//!
//! # Implementation
//! A `VT`/`VH` (`IT`/`IH`) switch is ideal, as ngspice's SPICE3 switches are
//! (`sw/swload.c`, `csw/cswload.c`): its resistance is exactly `RON` in the
//! on state and exactly `ROFF` in the off state, and the state changes only
//! when the control leaves the hysteresis band. A zero or negative `VH`
//! (`IH`) takes ngspice's inverted-band rule, under which a control that
//! enters the band toggles the state; with `VH = 0` the band is the threshold
//! itself.
//!
//! `SMOOTH` (an RSpice extension) replaces the step with a smooth transition
//! of that width, interpolated in log resistance:
//! ```text
//! ln R = ln RON + (ln ROFF - ln RON) * (1 - tanh((x - xt) / SMOOTH)) / 2
//! ```
//! where `xt` is the threshold the present hysteresis state crosses.
//!
//! An `ON`/`OFF` (`VON`/`VOFF`, `ION`/`IOFF`) card follows Xyce's and
//! PSpice's cubic log-resistance law between the two control values, again
//! exactly `RON`/`ROFF` outside them.

use super::behavioral::{BehavioralEnvironment, KernelPrograms, compiled_partial};
use super::traits::{MatrixStamper, NonlinearConvergenceCriteria, NonlinearDevice};
use crate::expr::{
    BinaryOp, CompiledExpr, Context, Expr, Function, LogarithmDomain, UnaryOp, Vm, compile_shared,
    parse_expression_strict,
};
use crate::{NodeId, Value};
use std::sync::Arc;

//=============================================================================
// Switch State
//=============================================================================

/// Switch state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchState {
    Off,
    On,
    /// Transitioning (used for hysteresis)
    Transitioning,
}

/// Monotonic phase of the one-shot SPICE initial-junction switch load.
/// Device-history rollback may restore electrical state, but it must never
/// move this solver phase backwards and replay instance `ON`/`OFF`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)]
pub enum SwitchInitialLoadPhase {
    Available,
    Pending,
    Consumed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XyceSwitchHysteresisSide {
    Off,
    On,
}

#[derive(Debug, Clone, Copy)]
struct XyceSwitchCurve {
    on: Value,
    off: Value,
    onh: Value,
    offh: Value,
    hysteresis_enabled: bool,
    sticky_off_transition: bool,
    last_state: Value,
    transition_hold: Option<XyceSwitchHysteresisSide>,
    pending_side: Option<XyceSwitchHysteresisSide>,
    departing_on: bool,
    off_departure_bridge_count: u8,
    pending_departing_on: bool,
    pending_off_departure_bridge_count: u8,
}

#[derive(Debug, Clone, Copy)]
struct XyceSwitchEvaluation {
    conductance: Value,
    dconductance_dcontrol: Value,
    state: SwitchState,
}

impl XyceSwitchCurve {
    fn new(
        on: Value,
        off: Value,
        onh: Value,
        offh: Value,
        hysteresis_enabled: bool,
        sticky_off_transition: bool,
    ) -> Self {
        Self {
            on,
            off,
            onh,
            offh,
            hysteresis_enabled,
            sticky_off_transition,
            last_state: 0.0,
            transition_hold: Some(XyceSwitchHysteresisSide::Off),
            pending_side: Some(XyceSwitchHysteresisSide::Off),
            departing_on: false,
            off_departure_bridge_count: 0,
            pending_departing_on: false,
            pending_off_departure_bridge_count: 0,
        }
    }

    fn set_initial_state(&mut self, state: SwitchState) {
        match state {
            SwitchState::On => {
                self.last_state = 1.0;
                self.transition_hold = Some(XyceSwitchHysteresisSide::On);
                self.pending_side = Some(XyceSwitchHysteresisSide::On);
                self.departing_on = false;
                self.off_departure_bridge_count = 0;
                self.pending_departing_on = false;
                self.pending_off_departure_bridge_count = 0;
            }
            SwitchState::Off | SwitchState::Transitioning => {
                self.last_state = 0.0;
                self.transition_hold = Some(XyceSwitchHysteresisSide::Off);
                self.pending_side = Some(XyceSwitchHysteresisSide::Off);
                self.departing_on = false;
                self.off_departure_bridge_count = 0;
                self.pending_departing_on = false;
                self.pending_off_departure_bridge_count = 0;
            }
        }
    }

    fn commit_pending_side(&mut self) {
        if let Some(side) = self.pending_side {
            self.transition_hold = Some(side);
        }
        self.departing_on = self.pending_departing_on;
        self.off_departure_bridge_count = self.pending_off_departure_bridge_count;
    }

    #[inline]
    fn safe_delta(delta: Value) -> Value {
        if delta.abs() >= 1.0e-12 {
            delta
        } else if delta.is_sign_negative() {
            -1.0e-12
        } else {
            1.0e-12
        }
    }

    fn interpolated_sensitivity(
        ron: Value,
        roff: Value,
        normalized_state: Value,
        dstate_dcontrol: Value,
    ) -> (Value, Value) {
        let state = normalized_state.clamp(0.0, 1.0);
        if state >= 1.0 {
            return (1.0 / ron, 0.0);
        }
        if state <= 0.0 {
            return (1.0 / roff, 0.0);
        }

        // Form log(sqrt(RON*ROFF)) without multiplying the endpoint
        // resistances.  The product can overflow or underflow even when both
        // authored resistances and both reciprocal conductances are exactly
        // representable.
        let lm = 0.5 * ron.ln() + 0.5 * roff.ln();
        let lr = ron.ln() - roff.ln();
        let x = 2.0 * state - 1.0;
        let conductance = (-lm - 0.75 * lr * x + 0.25 * lr * x * x * x).exp();
        let dconductance_dstate = conductance * 1.5 * lr * (x * x - 1.0);
        (conductance, dconductance_dstate * dstate_dcontrol)
    }

    fn evaluate(&mut self, control: Value, ron: Value, roff: Value) -> XyceSwitchEvaluation {
        let dstate_dcontrol = 1.0 / Self::safe_delta(self.on - self.off);
        let base_state = (control - self.off) * dstate_dcontrol;

        if !self.hysteresis_enabled {
            self.last_state = base_state;
            self.transition_hold = None;
            let (conductance, dconductance_dcontrol) =
                Self::interpolated_sensitivity(ron, roff, base_state, dstate_dcontrol);
            return XyceSwitchEvaluation {
                conductance,
                dconductance_dcontrol,
                state: switch_state_for_normalized_control(base_state),
            };
        }

        let previous_state = self.last_state;
        let hys_on_state = (control - self.off) / Self::safe_delta(self.onh - self.off);
        let hys_off_state = (control - self.offh) / Self::safe_delta(self.on - self.offh);

        match self.transition_hold.unwrap_or(if previous_state >= 1.0 {
            XyceSwitchHysteresisSide::On
        } else {
            XyceSwitchHysteresisSide::Off
        }) {
            XyceSwitchHysteresisSide::Off => {
                if base_state >= 1.0 || hys_off_state >= 1.0 {
                    self.last_state = hys_off_state;
                    self.pending_side = Some(XyceSwitchHysteresisSide::On);
                    self.pending_departing_on = false;
                    self.pending_off_departure_bridge_count = 0;
                    return XyceSwitchEvaluation {
                        conductance: 1.0 / ron,
                        dconductance_dcontrol: 0.0,
                        state: SwitchState::On,
                    };
                }
                let short_bridge_complete =
                    !self.sticky_off_transition && self.off_departure_bridge_count >= 2;
                if base_state <= 0.0 || (!short_bridge_complete && hys_off_state <= 0.0) {
                    self.last_state = hys_off_state;
                    self.pending_side = Some(XyceSwitchHysteresisSide::Off);
                    self.pending_departing_on = false;
                    self.pending_off_departure_bridge_count = 0;
                    return XyceSwitchEvaluation {
                        conductance: 1.0 / roff,
                        dconductance_dcontrol: 0.0,
                        state: SwitchState::Off,
                    };
                }

                let use_hysteresis_bridge = self.sticky_off_transition || !short_bridge_complete;
                let interpolation_state = if use_hysteresis_bridge {
                    hys_off_state
                } else {
                    base_state
                };
                self.last_state = interpolation_state;
                self.pending_side = Some(XyceSwitchHysteresisSide::Off);
                self.pending_departing_on = false;
                self.pending_off_departure_bridge_count = if self.sticky_off_transition {
                    0
                } else {
                    self.off_departure_bridge_count.saturating_add(1).min(2)
                };
                let (conductance, dconductance_dcontrol) =
                    Self::interpolated_sensitivity(ron, roff, interpolation_state, dstate_dcontrol);
                XyceSwitchEvaluation {
                    conductance,
                    dconductance_dcontrol,
                    state: SwitchState::Transitioning,
                }
            }
            XyceSwitchHysteresisSide::On => {
                if base_state >= 1.0 || hys_on_state >= 1.0 {
                    self.last_state = hys_on_state;
                    self.pending_side = Some(XyceSwitchHysteresisSide::On);
                    self.pending_departing_on = false;
                    self.pending_off_departure_bridge_count = 0;
                    return XyceSwitchEvaluation {
                        conductance: 1.0 / ron,
                        dconductance_dcontrol: 0.0,
                        state: SwitchState::On,
                    };
                }
                if base_state <= 0.0 || hys_on_state <= 0.0 {
                    self.last_state = hys_on_state;
                    self.pending_side = Some(XyceSwitchHysteresisSide::Off);
                    self.pending_departing_on = false;
                    self.pending_off_departure_bridge_count = 0;
                    return XyceSwitchEvaluation {
                        conductance: 1.0 / roff,
                        dconductance_dcontrol: 0.0,
                        state: SwitchState::Off,
                    };
                }

                self.last_state = hys_on_state;
                if self.departing_on {
                    self.pending_side = Some(XyceSwitchHysteresisSide::Off);
                    self.pending_departing_on = false;
                    self.pending_off_departure_bridge_count = 2;
                } else {
                    self.pending_side = Some(XyceSwitchHysteresisSide::On);
                    self.pending_departing_on = true;
                    self.pending_off_departure_bridge_count = 0;
                }
                let (conductance, dconductance_dcontrol) =
                    Self::interpolated_sensitivity(ron, roff, hys_on_state, dstate_dcontrol);
                XyceSwitchEvaluation {
                    conductance,
                    dconductance_dcontrol,
                    state: SwitchState::Transitioning,
                }
            }
        }
    }
}

/// The ideal switch's resistance in `state`: `RON` on, `ROFF` otherwise.
#[inline]
fn ideal_resistance(state: SwitchState, ron: Value, roff: Value) -> Value {
    if state == SwitchState::On { ron } else { roff }
}

/// The ideal switch's conductance in `state`: `1/RON` on, `1/ROFF` otherwise,
/// the two values `swload.c`/`cswload.c` stamp.
#[inline]
fn ideal_conductance(state: SwitchState, ron: Value, roff: Value) -> Value {
    1.0 / ideal_resistance(state, ron, roff)
}

/// The step an ideal switch allows while its control closes on the threshold
/// that would change its state: the law of ngspice's switch truncation
/// (`sw/swtrunc.c`, `csw/cswtrunc.c`) with a finer margin.
///
/// An off switch whose control rose by `last_change` over the step `dt` to
/// `control`, still below `VT + VH`, may move it by at most three quarters of
/// the remaining distance plus the margin in the next step; an on switch
/// falling toward `VT - VH` likewise. The step is scaled from the last one
/// by that ratio, so the control closes on the threshold geometrically: the
/// last point before the crossing is within about four margins of it, and
/// the step that crosses overshoots by about one margin at most.
///
/// Between those two points the output is a chord from one resistance's
/// level to the other's, so the margin is what places the change of state
/// in time. ngspice's fixed 50 mV (50 µA) leaves it up to a whole print step
/// late on a slow ramp. Here the margin is a thousandth, the relative
/// accuracy the solver holds the control itself to, of the band's scale
/// `|VT| + |VH|`, or of `unit` when the band is narrower than that. `None`
/// when the control is not approaching the threshold it would cross.
fn ideal_threshold_approach_limit(
    state: SwitchState,
    threshold: Value,
    hysteresis: Value,
    control: Value,
    last_change: Value,
    unit: Value,
    dt: Value,
) -> Option<Value> {
    let margin = 1.0e-3 * (threshold.abs() + hysteresis.abs()).max(unit);
    let max_change = if state == SwitchState::On {
        let reference = threshold - hysteresis;
        if !(control > reference && last_change < 0.0) {
            return None;
        }
        (reference - control) * 0.75 - margin
    } else {
        let reference = threshold + hysteresis;
        if !(control < reference && last_change > 0.0) {
            return None;
        }
        (reference - control) * 0.75 + margin
    };
    let limit = max_change / last_change * dt;
    (limit.is_finite() && limit > 0.0).then_some(limit)
}

/// The fraction of a step at which the control's linear interpolant from
/// `from` to `to` reaches the level that changes the `held` state. With a
/// positive band an off switch turns on above `threshold + hysteresis` and an
/// on switch off below `threshold - hysteresis`; a zero or negative band
/// toggles where the control enters or leaves `[threshold + hysteresis,
/// threshold - hysteresis]`, so the first of its two edges crossed counts. A
/// step that starts or ends on the level does not cross it.
fn ideal_threshold_crossing(
    held: SwitchState,
    threshold: Value,
    hysteresis: Value,
    from: Value,
    to: Value,
) -> Option<Value> {
    let crossing = |level: Value| {
        let (start, end) = (from - level, to - level);
        (start != 0.0 && end != 0.0 && start.signum() != end.signum())
            .then(|| start / (start - end))
    };
    let fraction = if hysteresis > 0.0 {
        match held {
            SwitchState::Off if to > from => crossing(threshold + hysteresis),
            SwitchState::On if to < from => crossing(threshold - hysteresis),
            _ => None,
        }
    } else if held == SwitchState::Transitioning {
        None
    } else {
        [threshold + hysteresis, threshold - hysteresis]
            .into_iter()
            .filter_map(crossing)
            .reduce(Value::min)
    };
    fraction.filter(|fraction| fraction.is_finite() && *fraction > 0.0 && *fraction < 1.0)
}

/// The state a switch with a positive hysteresis band takes at `control`:
/// on above `upper`, off below `lower`, and inside the band the state it
/// `held`.
#[inline]
fn banded_state(control: Value, upper: Value, lower: Value, held: SwitchState) -> SwitchState {
    if control > upper {
        SwitchState::On
    } else if control < lower {
        SwitchState::Off
    } else {
        held
    }
}

/// What a step attempt's Newton iterates have shown of an ideal switch with a
/// positive hysteresis band, which decides the state it holds inside the band.
///
/// The state at a candidate is decided by the control's path across the
/// step, and a Newton iterate is not on that path. `swload.c` and
/// `cswload.c` hold the previous iterate's state inside the band, which is
/// the accepted state wherever a step's first iterate is the accepted
/// solution, as it is in ngspice. This solver's first iterate is extrapolated
/// from the accepted history, and an extrapolation that overshoots the band
/// would latch a state that no solution of the step reached and that the
/// converged control, inside the band, never asks for. So the band holds the
/// accepted state until a solution of the step with the accepted state has
/// carried the control past the threshold that changes it: the switch has
/// then changed on the step's path, and the band holds the changed state,
/// as ngspice's does. A switch that drives its own control (its control
/// node is one of its terminals, or its control current flows through it)
/// can bring the control back inside the band once it has changed; without
/// that witness its iterates alternated between the two states and the step
/// never converged.
#[derive(Debug, Clone, Copy, Default)]
struct BandWitness {
    /// Whether the attempt's first iterate has been read; it is the
    /// extrapolated predictor, not a solution of the step.
    predicted: bool,
    /// The control of the last solution with the accepted state that crossed
    /// the threshold changing it: where the control's path, before the
    /// change, ends.
    carried: Option<Value>,
    /// Whether, after that crossing, a solution with the changed state took
    /// the control back past the other threshold: no state is consistent
    /// with the step.
    contradicted: bool,
}

impl BandWitness {
    /// The state at `control` for an iterate solved with `current`, the
    /// witness updated with what the iterate shows. Before the first accepted
    /// transient point there is no accepted state, and the iterate's is held.
    fn state(
        &mut self,
        (control, upper, lower): (Value, Value, Value),
        accepted: Option<SwitchState>,
        current: SwitchState,
    ) -> SwitchState {
        let Some(accepted) = accepted else {
            return banded_state(control, upper, lower, current);
        };
        let solved = std::mem::replace(&mut self.predicted, true);
        let held = if self.carried.is_some() {
            current
        } else {
            accepted
        };
        let next = banded_state(control, upper, lower, held);
        if solved && current == accepted && next != accepted {
            self.carried = Some(control);
        } else if solved && self.carried.is_some() && current != accepted && next == accepted {
            self.contradicted = true;
        }
        next
    }
}

#[inline]
fn switch_state_for_normalized_control(state: Value) -> SwitchState {
    if state >= 1.0 {
        SwitchState::On
    } else if state <= 0.0 {
        SwitchState::Off
    } else {
        SwitchState::Transitioning
    }
}

//=============================================================================
// Accepted transient checkpoint state
//=============================================================================

/// The switch family an accepted checkpoint row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum SwitchCheckpointKind {
    /// A voltage-controlled `S` switch.
    Voltage,
    /// A current-controlled `W` switch.
    Current,
}

impl SwitchCheckpointKind {
    #[doc(hidden)]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Voltage => "v",
            Self::Current => "i",
        }
    }

    #[doc(hidden)]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "v" => Some(Self::Voltage),
            "i" => Some(Self::Current),
            _ => None,
        }
    }
}

/// Accepted transient state of one voltage- or current-controlled switch:
/// every field a later step reads that the netlist does not fix. That is the
/// hysteresis state and band, the resistance pair the convergence test
/// compares, the control derivative the Xyce curve stamps, the curve's
/// committed and pending hysteresis sides, and the one-shot initial-load
/// phase.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct AcceptedSwitchCheckpoint {
    pub instance_name: String,
    pub kind: SwitchCheckpointKind,
    /// `[current_resistance, prev_resistance, d(conductance)/d(control),
    /// curve last state]`; the last is zero for a switch without a Xyce curve.
    pub values: [Value; 4],
    /// `[state, prev_state, in_hysteresis_band, initial_load_started,
    /// initial_load_pending, curve_present, transition_hold, pending_side,
    /// departing_on, off_departure_bridge_count, pending_departing_on,
    /// pending_off_departure_bridge_count]`. States are 0 off, 1 on,
    /// 2 transitioning; sides 0 none, 1 off, 2 on; the rest booleans or the
    /// bridge counts 0..=2. The curve codes are zero when no curve is present.
    pub codes: [u8; 12],
}

impl AcceptedSwitchCheckpoint {
    /// Range and finiteness checks that need no target circuit.
    #[doc(hidden)]
    pub fn validate_numeric_state(&self) -> Result<(), String> {
        let [
            current_resistance,
            prev_resistance,
            control_derivative,
            last_state,
        ] = self.values;
        let ranges: [u8; 12] = [2, 2, 1, 1, 1, 1, 2, 2, 1, 2, 1, 2];
        if self.instance_name.is_empty()
            || self.instance_name.chars().any(char::is_whitespace)
            || [current_resistance, prev_resistance]
                .iter()
                .any(|resistance| !resistance.is_finite() || *resistance <= 0.0)
            || !control_derivative.is_finite()
            || !last_state.is_finite()
            || self.codes.iter().zip(ranges).any(|(code, max)| *code > max)
            || (self.codes[4] == 1 && self.codes[3] == 0)
        {
            return Err(format!(
                "switch '{}' accepted state has invalid values",
                self.instance_name
            ));
        }
        Ok(())
    }
}

/// The mutable runtime both switch families carry.
#[derive(Debug, Clone, Copy)]
struct SwitchRuntime {
    state: SwitchState,
    prev_state: SwitchState,
    in_hysteresis_band: bool,
    current_resistance: Value,
    prev_resistance: Value,
    control_derivative: Value,
    initial_load_started: bool,
    initial_load_pending: bool,
    curve: Option<XyceSwitchCurve>,
}

/// What a switch's Newton iterations change in it, for a step that is to
/// start again.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct SwitchNonlinearState {
    runtime: SwitchRuntime,
    accepted: Option<SwitchState>,
    witness: BandWitness,
}

fn encode_switch_state(state: SwitchState) -> u8 {
    match state {
        SwitchState::Off => 0,
        SwitchState::On => 1,
        SwitchState::Transitioning => 2,
    }
}

fn decode_switch_state(code: u8) -> Option<SwitchState> {
    match code {
        0 => Some(SwitchState::Off),
        1 => Some(SwitchState::On),
        2 => Some(SwitchState::Transitioning),
        _ => None,
    }
}

fn encode_hysteresis_side(side: Option<XyceSwitchHysteresisSide>) -> u8 {
    match side {
        None => 0,
        Some(XyceSwitchHysteresisSide::Off) => 1,
        Some(XyceSwitchHysteresisSide::On) => 2,
    }
}

fn decode_hysteresis_side(code: u8) -> Option<Option<XyceSwitchHysteresisSide>> {
    match code {
        0 => Some(None),
        1 => Some(Some(XyceSwitchHysteresisSide::Off)),
        2 => Some(Some(XyceSwitchHysteresisSide::On)),
        _ => None,
    }
}

impl SwitchRuntime {
    fn checkpoint(&self, name: &str, kind: SwitchCheckpointKind) -> AcceptedSwitchCheckpoint {
        let curve = self.curve.as_ref();
        AcceptedSwitchCheckpoint {
            instance_name: name.to_owned(),
            kind,
            values: [
                self.current_resistance,
                self.prev_resistance,
                self.control_derivative,
                curve.map_or(0.0, |curve| curve.last_state),
            ],
            codes: [
                encode_switch_state(self.state),
                encode_switch_state(self.prev_state),
                u8::from(self.in_hysteresis_band),
                u8::from(self.initial_load_started),
                u8::from(self.initial_load_pending),
                u8::from(curve.is_some()),
                curve.map_or(0, |curve| encode_hysteresis_side(curve.transition_hold)),
                curve.map_or(0, |curve| encode_hysteresis_side(curve.pending_side)),
                curve.map_or(0, |curve| u8::from(curve.departing_on)),
                curve.map_or(0, |curve| curve.off_departure_bridge_count),
                curve.map_or(0, |curve| u8::from(curve.pending_departing_on)),
                curve.map_or(0, |curve| curve.pending_off_departure_bridge_count),
            ],
        }
    }

    /// The runtime `checkpoint` describes, on top of this one's model-owned
    /// curve parameters, or why the row cannot belong to this switch.
    fn restored(
        &self,
        name: &str,
        kind: SwitchCheckpointKind,
        checkpoint: &AcceptedSwitchCheckpoint,
    ) -> Result<Self, String> {
        if checkpoint.instance_name != name {
            return Err(format!(
                "switch instance mismatch: captured '{}', circuit has '{name}'",
                checkpoint.instance_name
            ));
        }
        if checkpoint.kind != kind {
            return Err(format!(
                "switch '{name}' family mismatch: captured '{}', circuit has '{}'",
                checkpoint.kind.tag(),
                kind.tag()
            ));
        }
        checkpoint.validate_numeric_state()?;
        let invalid = || format!("switch '{name}' accepted state has invalid values");
        let [
            current_resistance,
            prev_resistance,
            control_derivative,
            last_state,
        ] = checkpoint.values;
        let [
            state,
            prev_state,
            in_band,
            load_started,
            load_pending,
            curve_present,
            transition_hold,
            pending_side,
            departing_on,
            bridge_count,
            pending_departing_on,
            pending_bridge_count,
        ] = checkpoint.codes;
        let flag = |code: u8| match code {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
        let bridge = |code: u8| (code <= 2).then_some(code);
        let curve = match (self.curve, flag(curve_present).ok_or_else(invalid)?) {
            (Some(mut curve), true) => {
                curve.last_state = last_state;
                curve.transition_hold =
                    decode_hysteresis_side(transition_hold).ok_or_else(invalid)?;
                curve.pending_side = decode_hysteresis_side(pending_side).ok_or_else(invalid)?;
                curve.departing_on = flag(departing_on).ok_or_else(invalid)?;
                curve.off_departure_bridge_count = bridge(bridge_count).ok_or_else(invalid)?;
                curve.pending_departing_on = flag(pending_departing_on).ok_or_else(invalid)?;
                curve.pending_off_departure_bridge_count =
                    bridge(pending_bridge_count).ok_or_else(invalid)?;
                Some(curve)
            }
            (None, false) => {
                if last_state.to_bits() != 0
                    || [
                        transition_hold,
                        pending_side,
                        departing_on,
                        bridge_count,
                        pending_departing_on,
                        pending_bridge_count,
                    ]
                    .iter()
                    .any(|code| *code != 0)
                {
                    return Err(invalid());
                }
                None
            }
            _ => {
                return Err(format!(
                    "switch '{name}' piecewise-curve presence does not match the circuit's model"
                ));
            }
        };
        Ok(Self {
            state: decode_switch_state(state).ok_or_else(invalid)?,
            prev_state: decode_switch_state(prev_state).ok_or_else(invalid)?,
            in_hysteresis_band: flag(in_band).ok_or_else(invalid)?,
            current_resistance,
            prev_resistance,
            control_derivative,
            initial_load_started: flag(load_started).ok_or_else(invalid)?,
            initial_load_pending: flag(load_pending).ok_or_else(invalid)?,
            curve,
        })
    }
}

//=============================================================================
// Voltage-Controlled Switch
//=============================================================================

/// The ceiling a level 2 switch card takes when it names no `ILIMIT`.
const DEFAULT_LEVEL2_CURRENT_LIMIT: Value = 10.0;

/// Voltage-Controlled Switch (SPICE S element)
#[derive(Debug, Clone)]
pub struct VoltageSwitch {
    /// Instance name
    pub name: String,
    /// One-based MNA current row for an ill-conditioned link. Stays
    /// allocated across every state and trial of the switch.
    pub current_row: Option<NodeId>,
    /// Positive terminal
    pub node_pos: NodeId,
    /// Negative terminal
    pub node_neg: NodeId,
    /// Positive control node
    pub ctrl_pos: NodeId,
    /// Negative control node
    pub ctrl_neg: NodeId,

    // Model parameters
    /// Threshold voltage
    pub vt: Value,
    /// Hysteresis voltage
    pub vh: Value,
    /// On resistance
    pub ron: Value,
    /// Off resistance
    pub roff: Value,
    /// Width of the smooth transition (`SMOOTH`, an RSpice extension); zero,
    /// the default, is the ideal SPICE3 switch.
    pub smooth: Value,
    xyce_curve: Option<XyceSwitchCurve>,
    /// `LEVEL=2` takes the conductance from an arctangent of the control.
    arctan_curve: bool,
    /// `ILIMIT`: the ceiling on main-branch current.
    current_limit: Option<Value>,
    /// `VSER` on a level 1 card: a source in series with the switch.
    series_voltage: Value,
    /// The level 2 card that conducts from its negative terminal only.
    one_way: Option<OneWayConduction>,
    /// The conductance of the side a one-way switch blocks: the circuit's GMIN.
    pub blocked_conductance: Value,

    // State
    state: SwitchState,
    prev_state: SwitchState,
    /// The state at the last accepted transient point, `None` before one;
    /// see [`Self::stepped_since_accepted`].
    accepted_state: Option<SwitchState>,
    in_hysteresis_band: bool,
    /// What the present step attempt's iterates have shown; see
    /// [`BandWitness`].
    witness: BandWitness,
    current_resistance: Value,
    prev_resistance: Value,
    current_dg_dcontrol: Value,
    authored_initial_state: Option<SwitchState>,
    initial_load_started: bool,
    /// Whether the next nonlinear load must use the SPICE initial-junction
    /// state instead of evaluating the control quantity.
    initial_load_pending: bool,
    /// [`Self::physical_parameter_error`] and the two resistance logarithms
    /// for the parameter values they were computed from; see
    /// [`SwitchParameterCheck`].
    parameter_check: std::cell::Cell<Option<SwitchParameterCheck>>,
    /// Whether the transient dates this switch's changes; see
    /// [`Self::undated`].
    dates_changes: bool,
}

/// Where a one-way level 2 switch starts to conduct, as LTspice 26.1.1 runs
/// `VSER`, `EPSILON` and `ONEWAY`: the idealized diode's knee, its anode the
/// negative terminal and its conductance the control's.
#[derive(Debug, Clone, Copy)]
struct OneWayConduction {
    /// Voltage from negative to positive terminal where conduction begins.
    knee: Value,
    /// Width of the quadratic that rounds the knee.
    width: Value,
}

/// Physical terminal law shared by Newton loads and periodic samples.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct VoltageSwitchBranch {
    current_limit: Option<Value>,
    series_voltage: Value,
    directional_series: bool,
    roff: Value,
    one_way: Option<OneWayConduction>,
    blocked_conductance: Value,
    arctan_width: Option<Value>,
}

impl VoltageSwitchBranch {
    /// Main-branch current at conductance `g` and branch voltage `vmain`, with
    /// its slopes against the voltage and against `g`. `VSER` adds to a level 1
    /// branch's voltage. `ILIMIT` bends a level 2 card by a hyperbolic tangent
    /// and clamps a level 1 card outright.
    #[inline]
    pub fn main_branch(&self, g: Value, vmain: Value) -> (Value, Value, Value) {
        if let Some(one_way) = self.one_way {
            return self.one_way_branch(one_way, g, vmain);
        }
        let across = vmain + self.series_voltage;
        // LTspice 26.1.1: a smooth level 1 card with a series source conducts
        // by its control only against that source, and through ROFF with it.
        if across * self.series_voltage > 0.0 && self.directional_series {
            let goff = 1.0 / self.roff;
            return (goff * across, goff, 0.0);
        }
        match self.current_limit {
            Some(limit) if self.arctan_width.is_some() => {
                let bent = (g * across / limit).tanh();
                let slope = 1.0 - bent * bent;
                (limit * bent, g * slope, across * slope)
            }
            Some(limit) if (g * across).abs() > limit => (limit.copysign(across), 0.0, 0.0),
            _ => (g * across, g, across),
        }
    }

    /// The main branch of a one-way switch, whose current runs from the
    /// negative to the positive terminal past the knee and is GMIN elsewhere.
    fn one_way_branch(
        &self,
        law: OneWayConduction,
        g: Value,
        vmain: Value,
    ) -> (Value, Value, Value) {
        let goff = self.blocked_conductance;
        let bias = -vmain;
        if bias < law.knee {
            return (vmain * goff, goff, 0.0);
        }
        let limit = self.current_limit.unwrap_or(DEFAULT_LEVEL2_CURRENT_LIMIT);
        let (current, conductance) = crate::device::semiconductor::diode::idealized::conduction(
            bias,
            law.knee,
            1.0,
            g,
            law.width,
            Some(limit),
            goff,
        );
        let against_g =
            crate::device::semiconductor::diode::idealized::limited_conduction_slope_against_g(
                bias - law.knee,
                g,
                law.width,
                limit,
                goff,
            );
        (-current, conductance, -against_g)
    }

    /// Conductance on the level 2 curve and its control slope: the logarithm
    /// of the conductance runs along an arctangent of the control voltage over
    /// a width of `|VH|`, from `1 / ROFF` well below `VT` to `1 / RON` well above.
    fn arctan_control(
        width: Value,
        overdrive: Value,
        log_ron: Value,
        log_roff: Value,
    ) -> (Value, Value) {
        let scaled = if width > 0.0 {
            overdrive / width
        } else {
            Value::INFINITY.copysign(overdrive)
        };
        let gain = (log_roff - log_ron) / std::f64::consts::PI;
        let centre = -0.5 * (log_roff + log_ron);
        let g = (gain * scaled.atan() + centre).exp();
        let slope = if width > 0.0 {
            g * gain / (width * (1.0 + scaled * scaled))
        } else {
            0.0
        };
        (g, slope)
    }

    /// Level 2 uses the continuous control curve in place of the
    /// threshold or held-state law of a level 1 switch.
    pub fn arctan_conductance(&self, overdrive: Value, ron: Value) -> Option<(Value, Value)> {
        self.arctan_width
            .map(|width| Self::arctan_control(width, overdrive, ron.ln(), self.roff.ln()))
    }

    pub fn continuous_control(&self) -> bool {
        self.arctan_width.is_some_and(|width| width > 0.0)
    }
}

/// A voltage switch's parameter validation and the logarithms its law takes,
/// keyed by the exact bits of the parameters they were derived from.
///
/// The parameters are public fields, so a cache that trusted its own
/// invalidation could go stale; this one re-derives whenever any of the five
/// values reads differently, bit for bit, and otherwise returns what the same
/// arithmetic produced last time. The validation takes logarithms, a hypot
/// and an exponential, and the law asked for it at every evaluation.
#[derive(Debug, Clone, Copy)]
struct SwitchParameterCheck {
    key: [u64; 5],
    error: Option<&'static str>,
    log_ron: Value,
    log_roff: Value,
}

impl VoltageSwitch {
    /// Create a new voltage-controlled switch
    pub fn new(
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        ctrl_pos: NodeId,
        ctrl_neg: NodeId,
    ) -> Self {
        Self {
            name,
            current_row: None,
            node_pos,
            node_neg,
            ctrl_pos,
            ctrl_neg,
            vt: 0.0,
            vh: 0.0,
            ron: 1.0,
            roff: 1e6,
            smooth: 0.0,
            xyce_curve: None,
            arctan_curve: false,
            current_limit: None,
            series_voltage: 0.0,
            one_way: None,
            blocked_conductance: 1.0e-12,
            state: SwitchState::Off,
            prev_state: SwitchState::Off,
            accepted_state: None,
            in_hysteresis_band: false,
            witness: BandWitness::default(),
            current_resistance: 1e6,
            prev_resistance: 1e6,
            current_dg_dcontrol: 0.0,
            authored_initial_state: None,
            initial_load_started: false,
            initial_load_pending: false,
            parameter_check: std::cell::Cell::new(None),
            dates_changes: true,
        }
    }

    /// [`Self::physical_parameter_error`] and `ln(RON)`, `ln(ROFF)` for the
    /// current parameter values, derived once per distinct set of values.
    fn parameter_check(&self) -> SwitchParameterCheck {
        let key = [
            self.vt.to_bits(),
            self.vh.to_bits(),
            self.smooth.to_bits(),
            self.ron.to_bits(),
            self.roff.to_bits(),
        ];
        if let Some(check) = self.parameter_check.get()
            && check.key == key
        {
            return check;
        }
        let check = SwitchParameterCheck {
            key,
            error: self.physical_parameter_error(),
            log_ron: self.ron.ln(),
            log_roff: self.roff.ln(),
        };
        self.parameter_check.set(Some(check));
        check
    }

    /// Set model parameters
    pub fn with_params(mut self, params: &std::collections::HashMap<String, Value>) -> Self {
        if let Some(&v) = params.get("VT") {
            self.vt = v;
        }
        if let Some(&v) = params.get("VH") {
            self.vh = v;
        }
        if let Some(&v) = params.get("RON") {
            self.ron = v;
        }
        if let Some(&v) = params.get("ROFF") {
            self.roff = v;
        }
        if let Some(&v) = params.get("SMOOTH") {
            self.smooth = v;
        }
        self.arctan_curve = params
            .get("LEVEL")
            .is_some_and(|level| (*level - 2.0).abs() < 1.0e-9);
        let limit = params.get("ILIMIT").copied().filter(|amps| *amps > 0.0);
        self.current_limit = limit.or(self.arctan_curve.then_some(DEFAULT_LEVEL2_CURRENT_LIMIT));
        let series_voltage = params.get("VSER").copied().unwrap_or(0.0);
        let width = params.get("EPSILON").copied().unwrap_or(0.0).max(0.0);
        self.series_voltage = if self.arctan_curve {
            0.0
        } else {
            series_voltage
        };
        self.one_way = (self.arctan_curve
            && (series_voltage > 0.0 || width > 0.0 || params.contains_key("ONEWAY")))
        .then_some(OneWayConduction {
            knee: series_voltage.max(0.0),
            width,
        });
        if params.contains_key("VON")
            || params.contains_key("VOFF")
            || params.contains_key("VHON")
            || params.contains_key("VHOFF")
            || params.contains_key("ON")
            || params.contains_key("OFF")
            || params.contains_key("ONH")
            || params.contains_key("OFFH")
        {
            let on = params
                .get("ON")
                .or_else(|| params.get("VON"))
                .copied()
                .unwrap_or(1.0);
            let off = params
                .get("OFF")
                .or_else(|| params.get("VOFF"))
                .copied()
                .unwrap_or(0.0);
            let onh = params
                .get("ONH")
                .or_else(|| params.get("VHON"))
                .copied()
                .unwrap_or(on);
            let offh = params
                .get("OFFH")
                .or_else(|| params.get("VHOFF"))
                .copied()
                .unwrap_or(off);
            let hysteresis_enabled = params.contains_key("ONH")
                || params.contains_key("OFFH")
                || params.contains_key("VHON")
                || params.contains_key("VHOFF");
            self.xyce_curve = Some(XyceSwitchCurve::new(
                on,
                off,
                onh,
                offh,
                hysteresis_enabled,
                false,
            ));
        }
        self.current_resistance = match self.state {
            SwitchState::On => self.ron,
            SwitchState::Off => self.roff,
            SwitchState::Transitioning => self.geometric_mean_resistance(),
        };
        self.current_dg_dcontrol = 0.0;
        self.prev_resistance = self.current_resistance;
        self.prev_state = self.state;
        self
    }

    /// Prime ordinary operating-point history without consuming the one-shot
    /// initial-junction load. Xyce's `initJctFlag_` and ngspice's
    /// `MODEINITJCT` both keep instance `ON`/`OFF` authoritative for that
    /// first load; the solver's preparatory seed update is not itself a load.
    #[doc(hidden)]
    pub fn prime_operating_point_seed(&mut self, voltages: &[Value]) {
        if !self.initial_load_pending {
            self.update_from_solution(voltages);
        }
    }

    #[doc(hidden)]
    pub fn begin_initial_junction_load(&mut self) {
        if self.initial_load_started {
            return;
        }
        self.initial_load_started = true;
        self.initial_load_pending = true;
        self.install_initial_state(self.authored_initial_state.unwrap_or(SwitchState::Off));
    }

    #[doc(hidden)]
    pub fn initial_load_phase(&self) -> SwitchInitialLoadPhase {
        match (self.initial_load_started, self.initial_load_pending) {
            (false, _) => SwitchInitialLoadPhase::Available,
            (true, true) => SwitchInitialLoadPhase::Pending,
            (true, false) => SwitchInitialLoadPhase::Consumed,
        }
    }

    /// Keep initial-load phase monotonic across nonlinear rollback.
    #[doc(hidden)]
    pub fn retain_initial_load_progress(&mut self, phase: SwitchInitialLoadPhase) {
        if phase <= self.initial_load_phase() {
            return;
        }
        if phase == SwitchInitialLoadPhase::Pending {
            self.initial_load_started = false;
            self.begin_initial_junction_load();
        } else {
            self.initial_load_started = true;
            self.initial_load_pending = false;
        }
    }

    /// Set thresholds
    pub fn with_thresholds(mut self, vt: Value, vh: Value) -> Self {
        self.vt = vt;
        self.vh = vh;
        self
    }

    /// Set on/off resistances
    #[cfg(test)]
    pub fn with_resistances(mut self, ron: Value, roff: Value) -> Self {
        self.ron = ron;
        self.roff = roff;
        self.current_resistance = match self.state {
            SwitchState::On => self.ron,
            SwitchState::Off => self.roff,
            SwitchState::Transitioning => self.geometric_mean_resistance(),
        };
        self.current_dg_dcontrol = 0.0;
        self.prev_resistance = self.current_resistance;
        self.prev_state = self.state;
        self
    }

    /// Set initial hysteresis state.
    pub fn with_initial_state(mut self, state: SwitchState) -> Self {
        self.authored_initial_state = Some(state);
        self.initial_load_started = false;
        self.initial_load_pending = false;
        self.install_initial_state(state);
        self
    }

    /// A switch whose changes the transient does not date: one that holds a
    /// state for an output both of its states give alike wherever it
    /// changes, as a translated `hyst`'s leg does, so its change moves
    /// nothing the circuit integrates. It changes at the first accepted
    /// point past its threshold, as the code model it stands for does,
    /// without the threshold approach and the landing that date an ideal
    /// switch's change.
    pub fn undated(mut self) -> Self {
        self.dates_changes = false;
        self
    }

    /// Whether the transient dates this switch's changes; see
    /// [`Self::undated`].
    pub fn dates_changes(&self) -> bool {
        self.dates_changes
    }

    fn install_initial_state(&mut self, state: SwitchState) {
        self.state = state;
        self.in_hysteresis_band = false;
        self.current_resistance = match self.state {
            SwitchState::On => self.ron,
            SwitchState::Off => self.roff,
            SwitchState::Transitioning => self.geometric_mean_resistance(),
        };
        if let Some(curve) = &mut self.xyce_curve {
            curve.set_initial_state(state);
        }
        self.current_dg_dcontrol = 0.0;
        self.prev_resistance = self.current_resistance;
        self.prev_state = self.state;
    }

    /// Get current state
    pub fn state(&self) -> SwitchState {
        self.state
    }

    /// Get current resistance
    pub fn resistance(&self) -> Value {
        self.current_resistance
    }

    /// The main-branch conductance the small-signal stamp uses at
    /// `solution`: the switch's present conductance, and so the resistor
    /// whose Johnson noise `.NOISE` and transient noise inject.
    #[doc(hidden)]
    pub fn small_signal_conductance(&self, solution: &[Value]) -> Value {
        let voltage = |node: NodeId| {
            if node == 0 {
                0.0
            } else {
                solution.get(node - 1).copied().unwrap_or(Value::NAN)
            }
        };
        let (g, _) = self.control_sensitivity(voltage(self.ctrl_pos) - voltage(self.ctrl_neg));
        self.main_branch(g, voltage(self.node_pos) - voltage(self.node_neg))
            .1
    }

    /// Current from the positive to the negative terminal at `solution`.
    #[doc(hidden)]
    pub fn terminal_current(&self, solution: &[Value]) -> Value {
        if let Some(row) = self.current_row {
            return solution.get(row - 1).copied().unwrap_or(Value::NAN);
        }
        let voltage = |node: NodeId| {
            if node == 0 {
                0.0
            } else {
                solution.get(node - 1).copied().unwrap_or(Value::NAN)
            }
        };
        let vmain = voltage(self.node_pos) - voltage(self.node_neg);
        let g = 1.0 / self.current_resistance.max(1.0e-30);
        self.main_branch(g, vmain).0
    }

    /// The immutable part of a switch for periodic collocation. A held
    /// switch changes its control threshold, never its terminal law.
    #[doc(hidden)]
    #[inline]
    pub fn resolved_branch(&self) -> VoltageSwitchBranch {
        VoltageSwitchBranch {
            current_limit: self.current_limit,
            series_voltage: self.series_voltage,
            directional_series: self.smooth != 0.0 || self.xyce_curve.is_some(),
            roff: self.roff,
            one_way: self.one_way,
            blocked_conductance: self.blocked_conductance,
            arctan_width: self.arctan_curve.then_some(self.vh.abs()),
        }
    }

    #[inline]
    fn main_branch(&self, g: Value, vmain: Value) -> (Value, Value, Value) {
        self.resolved_branch().main_branch(g, vmain)
    }

    /// On level 2, VH determines curve width and carries no hysteresis.
    #[doc(hidden)]
    pub fn uses_arctan_control(&self) -> bool {
        self.arctan_curve
    }

    /// A control law that must be held or replayed for periodic analyses.
    #[doc(hidden)]
    pub fn has_stateful_control(&self) -> bool {
        !self.arctan_curve && (self.vh != 0.0 || self.xyce_curve.is_some())
    }

    fn arctan_conductance(&self, vctrl: Value) -> (Value, Value) {
        let check = self.parameter_check();
        VoltageSwitchBranch::arctan_control(
            self.vh.abs(),
            vctrl - self.vt,
            check.log_ron,
            check.log_roff,
        )
    }

    /// The next step this switch allows after the step `dt` from `accepted`
    /// to `candidate`, with the switch in the state the candidate left it:
    /// the control may close on the threshold it would cross by three
    /// quarters of the remaining distance plus a thousandth of the band's
    /// scale, never less than 1 mV (`SWtrunc`'s law, `sw/swtrunc.c`, with a
    /// finer margin than its 50 mV). Only the ideal switch has an instant to
    /// resolve; a smooth or curve switch's transition is resolved by the
    /// truncation error of what it drives.
    #[doc(hidden)]
    pub fn threshold_approach_step_limit(
        &self,
        accepted: &[Value],
        candidate: &[Value],
        dt: Value,
    ) -> Option<Value> {
        if !self.is_ideal() || !self.dates_changes {
            return None;
        }
        let control = |solution: &[Value]| {
            let voltage = |node: NodeId| {
                if node == 0 {
                    0.0
                } else {
                    solution.get(node - 1).copied().unwrap_or(Value::NAN)
                }
            };
            voltage(self.ctrl_pos) - voltage(self.ctrl_neg)
        };
        let now = control(candidate);
        ideal_threshold_approach_limit(
            self.state,
            self.vt,
            self.vh,
            now,
            now - control(accepted),
            1.0,
            dt,
        )
    }

    /// The control at `solution`, as the search for a crossing inside a
    /// locked step reads it, or `None` for a smooth or curve switch, whose
    /// transition is resolved by what it drives. At a `candidate` of the step
    /// it is the control of the step's solution with the accepted state
    /// where one crossed: that is the path the control takes until the
    /// switch changes, and a switch that drives its own control moves it
    /// once changed.
    #[doc(hidden)]
    pub fn crossing_control(&self, solution: &[Value], candidate: bool) -> Option<Value> {
        if !self.is_ideal() {
            return None;
        }
        let voltage = |node: NodeId| {
            if node == 0 {
                0.0
            } else {
                solution.get(node - 1).copied().unwrap_or(Value::NAN)
            }
        };
        let control = voltage(self.ctrl_pos) - voltage(self.ctrl_neg);
        Some(match self.witness.carried {
            Some(carried) if candidate => carried,
            _ => control,
        })
    }

    /// Where the control's chord from `from` to `to` crosses the threshold
    /// that changes the state the switch held at the accepted point, as a
    /// fraction of the chord. `None` when the chord keeps the held state.
    #[doc(hidden)]
    pub fn crossing_fraction(&self, from: Value, to: Value) -> Option<Value> {
        ideal_threshold_crossing(
            self.accepted_state.unwrap_or(self.state),
            self.vt,
            self.vh,
            from,
            to,
        )
    }

    fn runtime(&self) -> SwitchRuntime {
        SwitchRuntime {
            state: self.state,
            prev_state: self.prev_state,
            in_hysteresis_band: self.in_hysteresis_band,
            current_resistance: self.current_resistance,
            prev_resistance: self.prev_resistance,
            control_derivative: self.current_dg_dcontrol,
            initial_load_started: self.initial_load_started,
            initial_load_pending: self.initial_load_pending,
            curve: self.xyce_curve,
        }
    }

    /// This switch's accepted transient state, for a checkpoint.
    #[doc(hidden)]
    pub fn accepted_checkpoint(&self) -> AcceptedSwitchCheckpoint {
        self.runtime()
            .checkpoint(&self.name, SwitchCheckpointKind::Voltage)
    }

    /// Whether `checkpoint` is this switch's state, without restoring it.
    #[doc(hidden)]
    pub fn validate_accepted_checkpoint(
        &self,
        checkpoint: &AcceptedSwitchCheckpoint,
    ) -> Result<(), String> {
        self.runtime()
            .restored(&self.name, SwitchCheckpointKind::Voltage, checkpoint)
            .map(drop)
    }

    /// Restore the accepted transient state a checkpoint captured.
    #[doc(hidden)]
    pub fn restore_accepted_checkpoint(
        &mut self,
        checkpoint: &AcceptedSwitchCheckpoint,
    ) -> Result<(), String> {
        let runtime =
            self.runtime()
                .restored(&self.name, SwitchCheckpointKind::Voltage, checkpoint)?;
        self.state = runtime.state;
        self.prev_state = runtime.prev_state;
        self.accepted_state = Some(runtime.state);
        self.witness = BandWitness::default();
        self.in_hysteresis_band = runtime.in_hysteresis_band;
        self.current_resistance = runtime.current_resistance;
        self.prev_resistance = runtime.prev_resistance;
        self.current_dg_dcontrol = runtime.control_derivative;
        self.initial_load_started = runtime.initial_load_started;
        self.initial_load_pending = runtime.initial_load_pending;
        self.xyce_curve = runtime.curve;
        Ok(())
    }

    /// Whether every scalar needed by the ordinary and exact-HB memoryless
    /// laws has a physical, directly representable value.
    ///
    /// A finite positive resistance is not sufficient by itself: its
    /// reciprocal is the MNA conductance and must remain finite and nonzero.
    /// The steepest smooth-transition conductance derivative must also fit in
    /// a [`Value`], otherwise an otherwise valid endpoint pair can still
    /// produce an infinite Newton Jacobian near the switching threshold.
    #[doc(hidden)]
    pub fn physical_parameter_error(&self) -> Option<&'static str> {
        if !self.vt.is_finite() {
            return Some("VT must be finite");
        }
        if !self.vh.is_finite() {
            return Some("VH must be finite");
        }
        if !self.smooth.is_finite() || self.smooth < 0.0 {
            return Some("SMOOTH must be finite and nonnegative");
        }
        for (name, resistance) in [("RON", self.ron), ("ROFF", self.roff)] {
            if !resistance.is_finite() || resistance <= 0.0 {
                return Some(match name {
                    "RON" => "RON must be finite and positive",
                    _ => "ROFF must be finite and positive",
                });
            }
            let conductance = 1.0 / resistance;
            if !conductance.is_finite() || conductance <= 0.0 {
                return Some(match name {
                    "RON" => "1/RON must be finite and positive",
                    _ => "1/ROFF must be finite and positive",
                });
            }
        }
        let log_max_slope = self.max_transition_slope_log();
        if log_max_slope != Value::NEG_INFINITY {
            let max_slope = log_max_slope.exp();
            if !log_max_slope.is_finite()
                || log_max_slope > Value::MAX.ln()
                || !max_slope.is_finite()
                || max_slope <= 0.0
            {
                return Some("maximum |dg/dVctrl| must be finite and representable");
            }
        }
        None
    }

    /// Natural logarithm of the exact supremum of the native log-resistance
    /// transition's `|dg/dVctrl|` over all finite control voltages.
    ///
    /// With `m = (ln(RON) + ln(ROFF))/2` and
    /// `h = |ln(ROFF) - ln(RON)|/2`, the derivative magnitude is
    /// `exp(-m + h*y) * h * (1-y^2) / SMOOTH` for `y` in `[-1, 1]`. It reaches
    /// its maximum at `y = h/(hypot(h, 1) + 1)`. Keeping the calculation in
    /// log space avoids overflowing while deciding whether the Jacobian is
    /// representable. Without `SMOOTH` there is no such transition and no
    /// slope.
    fn max_transition_slope_log(&self) -> Value {
        let log_ron = self.ron.ln();
        let log_roff = self.roff.ln();
        let m = 0.5 * log_ron + 0.5 * log_roff;
        let h = 0.5 * (log_roff - log_ron).abs();
        if h == 0.0 || self.smooth == 0.0 {
            return Value::NEG_INFINITY;
        }

        let z = h / (h.hypot(1.0) + 1.0);
        -m + h * z + h.ln() - self.smooth.ln() + (-z * z).ln_1p()
    }

    /// Xyce ON/OFF/ONH/OFFH curves are stateful piecewise laws distinct from
    /// the native VT/SMOOTH equation. Exact HB must reject them until that
    /// complete curve is represented in its nonlinear kernel.
    #[doc(hidden)]
    pub fn uses_xyce_curve_semantics(&self) -> bool {
        self.xyce_curve.is_some()
    }

    /// Whether the switch is ideal: exactly `RON` or `ROFF` by state, with
    /// no transition between them (no `SMOOTH`, no `ON`/`OFF` curve).
    #[inline]
    pub(crate) fn is_ideal(&self) -> bool {
        self.smooth == 0.0 && self.xyce_curve.is_none() && !self.arctan_curve
    }

    /// Whether the present step attempt found no state this ideal switch can
    /// hold: a solution with its accepted state carried its control past the
    /// threshold that changes it, and a solution with the changed state
    /// carried it back past the other one. A switch that drives its own
    /// control across its whole band chatters there, and no step is short
    /// enough to resolve it.
    #[doc(hidden)]
    pub fn holds_no_consistent_state(&self) -> bool {
        self.witness.contradicted
    }

    /// Whether this is an ideal switch whose state differs from its state at
    /// the last accepted transient point: its conductance stepped between
    /// RON and ROFF inside the step to the present candidate. The step lands
    /// where the candidate does, so the circuit's solution steps there too;
    /// nothing inside the interval passed between the two.
    #[doc(hidden)]
    pub fn stepped_since_accepted(&self) -> bool {
        self.is_ideal()
            && self
                .accepted_state
                .is_some_and(|accepted| accepted != self.state)
    }

    #[inline]
    fn geometric_mean_resistance(&self) -> Value {
        (0.5 * self.ron.ln() + 0.5 * self.roff.ln()).exp()
    }

    /// What the Newton iterations of a step change.
    #[doc(hidden)]
    pub fn nonlinear_state(&self) -> SwitchNonlinearState {
        SwitchNonlinearState {
            runtime: self.runtime(),
            accepted: self.accepted_state,
            witness: self.witness,
        }
    }

    /// Return to `state`, as [`Self::nonlinear_state`] found it.
    #[doc(hidden)]
    pub fn restore_nonlinear_state(&mut self, state: SwitchNonlinearState) {
        let runtime = state.runtime;
        self.accepted_state = state.accepted;
        self.witness = state.witness;
        self.state = runtime.state;
        self.prev_state = runtime.prev_state;
        self.in_hysteresis_band = runtime.in_hysteresis_band;
        self.current_resistance = runtime.current_resistance;
        self.prev_resistance = runtime.prev_resistance;
        self.current_dg_dcontrol = runtime.control_derivative;
        self.initial_load_started = runtime.initial_load_started;
        self.initial_load_pending = runtime.initial_load_pending;
        self.xyce_curve = runtime.curve;
    }

    /// Whether the switch is a resistor and nothing else, of `RON` or `ROFF`
    /// by the state its control puts it in.
    #[doc(hidden)]
    pub fn is_switched_resistor(&self) -> bool {
        self.is_ideal()
            && self.current_limit.is_none()
            && self.series_voltage == 0.0
            && self.one_way.is_none()
            && self.parameter_check().error.is_none()
    }

    /// The conductance of a [switched resistor](Self::is_switched_resistor)
    /// in its present state.
    #[doc(hidden)]
    #[inline]
    pub fn state_conductance(&self) -> Value {
        ideal_conductance(self.state, self.ron, self.roff)
    }

    /// Commit hysteresis-side state after an accepted transient timestep.
    pub fn commit_transient_hysteresis(&mut self) {
        self.accepted_state = Some(self.state);
        self.witness = BandWitness::default();
        if let Some(curve) = &mut self.xyce_curve {
            curve.commit_pending_side();
        }
    }

    /// Calculate resistance based on control voltage and the present state.
    fn calculate_resistance(&self, vctrl: Value) -> Value {
        if self.is_ideal() && self.parameter_check().error.is_none() {
            return ideal_resistance(self.state, self.ron, self.roff);
        }
        let (g, _) = self.control_sensitivity(vctrl);
        1.0 / g
    }

    #[inline]
    fn effective_threshold(&self) -> Value {
        if self.vh < 0.0 {
            match self.state {
                SwitchState::Off => self.vt - self.vh,
                SwitchState::On => self.vt + self.vh,
                SwitchState::Transitioning => self.vt,
            }
        } else {
            match self.state {
                SwitchState::Off => self.vt + self.vh,
                SwitchState::On => self.vt - self.vh,
                SwitchState::Transitioning => self.vt,
            }
        }
    }

    /// Evaluate main-branch conductance and its control derivative.
    ///
    /// Returns `(g, dg/dvctrl)` for the current hysteresis state. The ideal
    /// switch's conductance is `1/RON` or `1/ROFF` by state alone, with no
    /// control derivative, as `swload.c` stamps it.
    fn control_sensitivity(&self, vctrl: Value) -> (Value, Value) {
        if !vctrl.is_finite() {
            return (Value::NAN, Value::NAN);
        }
        let check = self.parameter_check();
        if check.error.is_some() {
            return (Value::NAN, Value::NAN);
        }
        if self.arctan_curve {
            return self.arctan_conductance(vctrl);
        }
        if self.xyce_curve.is_some() {
            return (1.0 / self.current_resistance, self.current_dg_dcontrol);
        }
        if self.is_ideal() {
            return (ideal_conductance(self.state, self.ron, self.roff), 0.0);
        }

        let vt_eff = self.effective_threshold();
        let smooth = self.smooth;
        let x = (vctrl - vt_eff) / smooth;
        let tanh_x = x.tanh();
        let f = 0.5 * (1.0 - tanh_x);

        // Interpolate in log-R domain (SPICE-compatible smooth transition).
        let log_ron = check.log_ron;
        let log_roff = check.log_roff;
        let dlog_r = log_roff - log_ron;
        let log_r = log_ron + dlog_r * f;
        let g = (-log_r).exp();

        // d/dx tanh(x) = sech^2(x) = 1 - tanh^2(x)
        let sech2 = 1.0 - tanh_x * tanh_x;
        let dg_dvctrl = if dlog_r == 0.0 || sech2 == 0.0 {
            0.0
        } else {
            // Form the exact derivative in log space. Validation above proves
            // its global maximum is representable, while this avoids an
            // overflowing D/SMOOTH intermediate for low-conductance curves.
            let log_abs_derivative =
                -log_r + dlog_r.abs().ln() + sech2.ln() - std::f64::consts::LN_2 - smooth.ln();
            log_abs_derivative.exp().copysign(dlog_r)
        };

        (g, dg_dvctrl)
    }

    /// Update state based on control voltage (with hysteresis). As in
    /// `swload.c`, only a positive `VH` holds the state inside its band; a
    /// zero or negative one toggles it on entering the band.
    fn update_state(&mut self, vctrl: Value) {
        if self.vh <= 0.0 {
            let lower = self.vt + self.vh;
            let upper = self.vt - self.vh;
            if vctrl > upper {
                self.state = SwitchState::On;
                self.in_hysteresis_band = false;
            } else if vctrl < lower {
                self.state = SwitchState::Off;
                self.in_hysteresis_band = false;
            } else if !self.in_hysteresis_band {
                self.state = match self.state {
                    SwitchState::Off => SwitchState::On,
                    SwitchState::On => SwitchState::Off,
                    SwitchState::Transitioning => SwitchState::Transitioning,
                };
                self.in_hysteresis_band = true;
            }
            return;
        }

        self.in_hysteresis_band = false;
        self.state = self.witness.state(
            (vctrl, self.vt + self.vh, self.vt - self.vh),
            self.accepted_state,
            self.state,
        );
    }

    fn update_from_solution(&mut self, voltages: &[Value]) {
        let vctrl_pos = if self.ctrl_pos > 0 {
            voltages[self.ctrl_pos - 1]
        } else {
            0.0
        };
        let vctrl_neg = if self.ctrl_neg > 0 {
            voltages[self.ctrl_neg - 1]
        } else {
            0.0
        };
        let vctrl = vctrl_pos - vctrl_neg;

        self.prev_state = self.state;
        self.prev_resistance = self.current_resistance;
        if self.arctan_curve {
            let (g, slope) = self.arctan_conductance(vctrl);
            self.state = SwitchState::Transitioning;
            self.in_hysteresis_band = false;
            self.current_resistance = 1.0 / g;
            self.current_dg_dcontrol = slope;
        } else if let Some(curve) = &mut self.xyce_curve {
            let evaluation = curve.evaluate(vctrl, self.ron, self.roff);
            self.state = evaluation.state;
            self.in_hysteresis_band = false;
            self.current_resistance = 1.0 / evaluation.conductance;
            self.current_dg_dcontrol = evaluation.dconductance_dcontrol;
        } else {
            self.update_state(vctrl);
            self.current_resistance = self.calculate_resistance(vctrl);
            self.current_dg_dcontrol = 0.0;
        }
    }
}

/// KCL sees an explicit current. Normalize its constitutive row by the
/// larger of 1 and |g|, giving Vp - Vn - R I = 0 for a strong ohmic link
/// and g (Vp - Vn) - I = 0 for a weak one. A clamped (zero-slope) branch
/// remains a current equation without forming an infinite resistance.
#[inline]
fn stamp_switch_current(
    matrix: &mut impl MatrixStamper,
    row: NodeId,
    terminals: (NodeId, NodeId),
    slope: Value,
    controls: &[(NodeId, Value)],
    offset: Value,
) {
    let (p, n) = terminals;
    let scale = 1. / slope.abs().max(1.);
    matrix.stamp(p, row, 1.);
    matrix.stamp(n, row, -1.);
    matrix.stamp(row, p, slope * scale);
    matrix.stamp(row, n, -slope * scale);
    matrix.stamp(row, row, -scale);
    for &(column, derivative) in controls {
        matrix.stamp(row, column, derivative * scale);
    }
    matrix.stamp_rhs(row, -offset * scale);
}

impl NonlinearDevice for VoltageSwitch {
    fn update(&mut self, voltages: &[Value]) {
        if self.initial_load_pending {
            self.initial_load_pending = false;
            self.prev_state = self.state;
            self.prev_resistance = self.current_resistance;
            return;
        }
        self.update_from_solution(voltages);
    }

    fn stamp_nonlinear(
        &self,
        voltages: &[Value],
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        let vp = if self.node_pos > 0 {
            voltages[self.node_pos - 1]
        } else {
            0.0
        };
        let vn = if self.node_neg > 0 {
            voltages[self.node_neg - 1]
        } else {
            0.0
        };
        let vctrl_pos = if self.ctrl_pos > 0 {
            voltages[self.ctrl_pos - 1]
        } else {
            0.0
        };
        let vctrl_neg = if self.ctrl_neg > 0 {
            voltages[self.ctrl_neg - 1]
        } else {
            0.0
        };
        let vctrl = vctrl_pos - vctrl_neg;
        let vmain = vp - vn;
        let (conductance, dg_dvctrl) = self.control_sensitivity(vctrl);
        // I(p->n) = g(vctrl) * (vp - vn), bent by any current limit.
        let (i, g, di_dg) = self.main_branch(conductance, vmain);
        let gm_ctrl = dg_dvctrl * di_dg;

        if let Some(row) = self.current_row {
            // Form the linearization at the differential voltage before
            // multiplying by g. Separate g*vp and g*vn lose weak currents.
            stamp_switch_current(
                matrix,
                row,
                (self.node_pos, self.node_neg),
                g,
                &[(self.ctrl_pos, gm_ctrl), (self.ctrl_neg, -gm_ctrl)],
                i - g * vmain - gm_ctrl * vctrl,
            );
            return;
        }

        // Linearization: I ≈ Σ J_k * x_k + Ieq
        let ieq = i - (g * vp) - (-g * vn) - (gm_ctrl * vctrl_pos) - (-gm_ctrl * vctrl_neg);

        // Main branch Jacobian terms.
        matrix.stamp(self.node_pos, self.node_pos, g);
        matrix.stamp(self.node_pos, self.node_neg, -g);
        matrix.stamp(self.node_neg, self.node_pos, -g);
        matrix.stamp(self.node_neg, self.node_neg, g);

        // Control Jacobian terms (row coupling to control nodes).
        matrix.stamp(self.node_pos, self.ctrl_pos, gm_ctrl);
        matrix.stamp(self.node_pos, self.ctrl_neg, -gm_ctrl);
        matrix.stamp(self.node_neg, self.ctrl_pos, -gm_ctrl);
        matrix.stamp(self.node_neg, self.ctrl_neg, gm_ctrl);

        // Equivalent current source for linearized residual.
        matrix.stamp_rhs(self.node_pos, -ieq);
        matrix.stamp_rhs(self.node_neg, ieq);
    }

    fn is_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        if self.state != self.prev_state {
            return false;
        }

        let tolerance = criteria.voltage_tolerance();
        let denom = self
            .current_resistance
            .abs()
            .max(self.prev_resistance.abs())
            .max(1e-12);
        let rel = (self.current_resistance - self.prev_resistance).abs() / denom;
        rel < tolerance.max(1e-3)
    }
}

//=============================================================================
// Current-Controlled Switch
//=============================================================================

/// Current-Controlled Switch (SPICE W element)
#[derive(Debug, Clone)]
pub struct CurrentSwitch {
    /// Instance name
    pub name: String,
    /// One-based MNA current row for an ill-conditioned link. Stays
    /// allocated across every state and trial of the switch.
    pub current_row: Option<NodeId>,
    /// Positive terminal
    pub node_pos: NodeId,
    /// Negative terminal
    pub node_neg: NodeId,
    /// Branch index of the controlling current source
    pub ctrl_branch: Option<NodeId>,
    /// Name of controlling voltage source (for reference)
    pub ctrl_source: String,

    // Model parameters
    /// Threshold current
    pub it: Value,
    /// Hysteresis current
    pub ih: Value,
    /// On resistance
    pub ron: Value,
    /// Off resistance
    pub roff: Value,
    /// Width of the smooth transition (`SMOOTH`, an RSpice extension); zero,
    /// the default, is the ideal SPICE3 switch.
    pub smooth: Value,
    xyce_curve: Option<XyceSwitchCurve>,

    // State
    state: SwitchState,
    prev_state: SwitchState,
    /// The state at the last accepted transient point, `None` before one;
    /// see [`VoltageSwitch::stepped_since_accepted`].
    accepted_state: Option<SwitchState>,
    in_hysteresis_band: bool,
    /// See [`VoltageSwitch`]'s `witness`.
    witness: BandWitness,
    current_resistance: Value,
    prev_resistance: Value,
    current_dg_dictrl: Value,
    authored_initial_state: Option<SwitchState>,
    initial_load_started: bool,
    initial_load_pending: bool,
    /// See [`VoltageSwitch::undated`].
    dates_changes: bool,
}

impl CurrentSwitch {
    /// Create a new current-controlled switch
    pub fn new(name: String, node_pos: NodeId, node_neg: NodeId, ctrl_source: String) -> Self {
        Self {
            name,
            current_row: None,
            node_pos,
            node_neg,
            ctrl_branch: None,
            ctrl_source,
            it: 0.0,
            ih: 0.0,
            ron: 1.0,
            roff: 1e6,
            smooth: 0.0,
            xyce_curve: None,
            state: SwitchState::Off,
            prev_state: SwitchState::Off,
            accepted_state: None,
            in_hysteresis_band: false,
            witness: BandWitness::default(),
            current_resistance: 1e6,
            prev_resistance: 1e6,
            current_dg_dictrl: 0.0,
            authored_initial_state: None,
            initial_load_started: false,
            initial_load_pending: false,
            dates_changes: true,
        }
    }

    /// Set the controlling branch index
    pub fn set_ctrl_branch(&mut self, branch: NodeId) {
        self.ctrl_branch = Some(branch);
    }

    /// Set model parameters
    pub fn with_params(mut self, params: &std::collections::HashMap<String, Value>) -> Self {
        if let Some(&v) = params.get("IT") {
            self.it = v;
        }
        if let Some(&v) = params.get("IH") {
            self.ih = v;
        }
        if let Some(&v) = params.get("RON") {
            self.ron = v.max(1e-6);
        }
        if let Some(&v) = params.get("ROFF") {
            self.roff = v.max(1e-6);
        }
        if let Some(&v) = params.get("SMOOTH") {
            // Zero keeps the ideal switch; a positive width keeps its old
            // 1 nA floor. A negative or non-finite one is refused by
            // `physical_parameter_error`.
            self.smooth = if v > 0.0 { v.max(1e-9) } else { v };
        }
        if params.contains_key("ION")
            || params.contains_key("IOFF")
            || params.contains_key("IHON")
            || params.contains_key("IHOFF")
            || params.contains_key("ON")
            || params.contains_key("OFF")
            || params.contains_key("ONH")
            || params.contains_key("OFFH")
        {
            let on = params
                .get("ON")
                .or_else(|| params.get("ION"))
                .copied()
                .unwrap_or(1.0e-3);
            let off = params
                .get("OFF")
                .or_else(|| params.get("IOFF"))
                .copied()
                .unwrap_or(0.0);
            let onh = params
                .get("ONH")
                .or_else(|| params.get("IHON"))
                .copied()
                .unwrap_or(on);
            let offh = params
                .get("OFFH")
                .or_else(|| params.get("IHOFF"))
                .copied()
                .unwrap_or(off);
            let hysteresis_enabled = params.contains_key("ONH")
                || params.contains_key("OFFH")
                || params.contains_key("IHON")
                || params.contains_key("IHOFF");
            self.xyce_curve = Some(XyceSwitchCurve::new(
                on,
                off,
                onh,
                offh,
                hysteresis_enabled,
                true,
            ));
        }
        self.current_resistance = match self.state {
            SwitchState::On => self.ron,
            SwitchState::Off => self.roff,
            SwitchState::Transitioning => (self.ron * self.roff).sqrt(),
        };
        self.current_dg_dictrl = 0.0;
        self.prev_resistance = self.current_resistance;
        self.prev_state = self.state;
        self
    }

    /// Set thresholds
    pub fn with_thresholds(mut self, it: Value, ih: Value) -> Self {
        self.it = it;
        self.ih = ih;
        self
    }

    /// Set on/off resistances
    #[cfg(test)]
    pub fn with_resistances(mut self, ron: Value, roff: Value) -> Self {
        self.ron = ron.max(1e-6);
        self.roff = roff.max(1e-6);
        self.current_resistance = match self.state {
            SwitchState::On => self.ron,
            SwitchState::Off => self.roff,
            SwitchState::Transitioning => (self.ron * self.roff).sqrt(),
        };
        self.current_dg_dictrl = 0.0;
        self.prev_resistance = self.current_resistance;
        self.prev_state = self.state;
        self
    }

    /// Set initial hysteresis state.
    pub fn with_initial_state(mut self, state: SwitchState) -> Self {
        self.authored_initial_state = Some(state);
        self.initial_load_started = false;
        self.initial_load_pending = false;
        self.install_initial_state(state);
        self
    }

    /// See [`VoltageSwitch::undated`].
    pub fn undated(mut self) -> Self {
        self.dates_changes = false;
        self
    }

    /// See [`VoltageSwitch::dates_changes`].
    pub fn dates_changes(&self) -> bool {
        self.dates_changes
    }

    fn install_initial_state(&mut self, state: SwitchState) {
        self.state = state;
        self.in_hysteresis_band = false;
        self.current_resistance = match self.state {
            SwitchState::On => self.ron,
            SwitchState::Off => self.roff,
            SwitchState::Transitioning => (self.ron * self.roff).sqrt(),
        };
        if let Some(curve) = &mut self.xyce_curve {
            curve.set_initial_state(state);
        }
        self.current_dg_dictrl = 0.0;
        self.prev_resistance = self.current_resistance;
        self.prev_state = self.state;
    }

    #[doc(hidden)]
    pub fn prime_operating_point_seed(&mut self, voltages: &[Value]) {
        if !self.initial_load_pending {
            self.update_from_solution(voltages);
        }
    }

    #[doc(hidden)]
    pub fn begin_initial_junction_load(&mut self) {
        if self.initial_load_started {
            return;
        }
        self.initial_load_started = true;
        self.initial_load_pending = true;
        self.install_initial_state(self.authored_initial_state.unwrap_or(SwitchState::Off));
    }

    #[doc(hidden)]
    pub fn initial_load_phase(&self) -> SwitchInitialLoadPhase {
        match (self.initial_load_started, self.initial_load_pending) {
            (false, _) => SwitchInitialLoadPhase::Available,
            (true, true) => SwitchInitialLoadPhase::Pending,
            (true, false) => SwitchInitialLoadPhase::Consumed,
        }
    }

    #[doc(hidden)]
    pub fn retain_initial_load_progress(&mut self, phase: SwitchInitialLoadPhase) {
        if phase <= self.initial_load_phase() {
            return;
        }
        if phase == SwitchInitialLoadPhase::Pending {
            self.initial_load_started = false;
            self.begin_initial_junction_load();
        } else {
            self.initial_load_started = true;
            self.initial_load_pending = false;
        }
    }

    /// Get current state
    pub fn state(&self) -> SwitchState {
        self.state
    }

    /// Get current resistance
    pub fn resistance(&self) -> Value {
        self.current_resistance
    }

    /// The main-branch conductance the small-signal stamp uses at
    /// `solution`: the switch's present conductance, and so the resistor
    /// whose Johnson noise `.NOISE` and transient noise inject.
    #[doc(hidden)]
    pub fn small_signal_conductance(&self, solution: &[Value]) -> Value {
        self.control_sensitivity(self.control_current(solution)).0
    }

    fn control_current(&self, solution: &[Value]) -> Value {
        match self.ctrl_branch {
            Some(branch) if branch > 0 && branch <= solution.len() => solution[branch - 1],
            _ => 0.0,
        }
    }

    /// The next step this switch allows after the step `dt` from `accepted`
    /// to `candidate`: the control current may close on the threshold it
    /// would cross by three quarters of the remaining distance plus a
    /// thousandth of the band's scale, never less than 1 µA (`CSWtrunc`'s
    /// law, `csw/cswtrunc.c`, with a finer margin than its 50 µA).
    ///
    /// ngspice-46 never stores the control current that routine reads (the
    /// store is commented out in `cswload.c`, marked FIXME), so its limit is
    /// always inert and a current switch's change of state lands wherever
    /// the step happens to fall. That is a reference defect; the limit is
    /// applied here, so the instant a current switch changes state is
    /// resolved as a voltage switch's is.
    #[doc(hidden)]
    pub fn threshold_approach_step_limit(
        &self,
        accepted: &[Value],
        candidate: &[Value],
        dt: Value,
    ) -> Option<Value> {
        if !self.is_ideal() || !self.dates_changes {
            return None;
        }
        let now = self.control_current(candidate);
        ideal_threshold_approach_limit(
            self.state,
            self.it,
            self.ih,
            now,
            now - self.control_current(accepted),
            1.0e-3,
            dt,
        )
    }

    /// See [`VoltageSwitch::crossing_control`].
    #[doc(hidden)]
    pub fn crossing_control(&self, solution: &[Value], candidate: bool) -> Option<Value> {
        if !self.is_ideal() {
            return None;
        }
        Some(match self.witness.carried {
            Some(carried) if candidate => carried,
            _ => self.control_current(solution),
        })
    }

    /// See [`VoltageSwitch::crossing_fraction`].
    #[doc(hidden)]
    pub fn crossing_fraction(&self, from: Value, to: Value) -> Option<Value> {
        ideal_threshold_crossing(
            self.accepted_state.unwrap_or(self.state),
            self.it,
            self.ih,
            from,
            to,
        )
    }

    fn runtime(&self) -> SwitchRuntime {
        SwitchRuntime {
            state: self.state,
            prev_state: self.prev_state,
            in_hysteresis_band: self.in_hysteresis_band,
            current_resistance: self.current_resistance,
            prev_resistance: self.prev_resistance,
            control_derivative: self.current_dg_dictrl,
            initial_load_started: self.initial_load_started,
            initial_load_pending: self.initial_load_pending,
            curve: self.xyce_curve,
        }
    }

    /// This switch's accepted transient state, for a checkpoint.
    #[doc(hidden)]
    pub fn accepted_checkpoint(&self) -> AcceptedSwitchCheckpoint {
        self.runtime()
            .checkpoint(&self.name, SwitchCheckpointKind::Current)
    }

    /// Whether `checkpoint` is this switch's state, without restoring it.
    #[doc(hidden)]
    pub fn validate_accepted_checkpoint(
        &self,
        checkpoint: &AcceptedSwitchCheckpoint,
    ) -> Result<(), String> {
        self.runtime()
            .restored(&self.name, SwitchCheckpointKind::Current, checkpoint)
            .map(drop)
    }

    /// Restore the accepted transient state a checkpoint captured.
    #[doc(hidden)]
    pub fn restore_accepted_checkpoint(
        &mut self,
        checkpoint: &AcceptedSwitchCheckpoint,
    ) -> Result<(), String> {
        let runtime =
            self.runtime()
                .restored(&self.name, SwitchCheckpointKind::Current, checkpoint)?;
        self.state = runtime.state;
        self.prev_state = runtime.prev_state;
        self.accepted_state = Some(runtime.state);
        self.witness = BandWitness::default();
        self.in_hysteresis_band = runtime.in_hysteresis_band;
        self.current_resistance = runtime.current_resistance;
        self.prev_resistance = runtime.prev_resistance;
        self.current_dg_dictrl = runtime.control_derivative;
        self.initial_load_started = runtime.initial_load_started;
        self.initial_load_pending = runtime.initial_load_pending;
        self.xyce_curve = runtime.curve;
        Ok(())
    }

    /// What the Newton iterations of a step change.
    #[doc(hidden)]
    pub fn nonlinear_state(&self) -> SwitchNonlinearState {
        SwitchNonlinearState {
            runtime: self.runtime(),
            accepted: self.accepted_state,
            witness: self.witness,
        }
    }

    /// Return to `state`, as [`Self::nonlinear_state`] found it.
    #[doc(hidden)]
    pub fn restore_nonlinear_state(&mut self, state: SwitchNonlinearState) {
        let runtime = state.runtime;
        self.accepted_state = state.accepted;
        self.witness = state.witness;
        self.state = runtime.state;
        self.prev_state = runtime.prev_state;
        self.in_hysteresis_band = runtime.in_hysteresis_band;
        self.current_resistance = runtime.current_resistance;
        self.prev_resistance = runtime.prev_resistance;
        self.current_dg_dictrl = runtime.control_derivative;
        self.initial_load_started = runtime.initial_load_started;
        self.initial_load_pending = runtime.initial_load_pending;
        self.xyce_curve = runtime.curve;
    }

    /// Whether the switch is a resistor and nothing else, of `RON` or `ROFF`
    /// by the state its control puts it in.
    #[doc(hidden)]
    pub fn is_switched_resistor(&self) -> bool {
        self.is_ideal() && self.physical_parameter_error().is_none()
    }

    /// The conductance of a [switched resistor](Self::is_switched_resistor)
    /// in its present state.
    #[doc(hidden)]
    #[inline]
    pub fn state_conductance(&self) -> Value {
        ideal_conductance(self.state, self.ron, self.roff)
    }

    /// Commit hysteresis-side state after an accepted transient timestep.
    pub fn commit_transient_hysteresis(&mut self) {
        self.accepted_state = Some(self.state);
        self.witness = BandWitness::default();
        if let Some(curve) = &mut self.xyce_curve {
            curve.commit_pending_side();
        }
    }

    /// See [`VoltageSwitch::holds_no_consistent_state`].
    #[doc(hidden)]
    pub fn holds_no_consistent_state(&self) -> bool {
        self.witness.contradicted
    }

    /// See [`VoltageSwitch::stepped_since_accepted`].
    #[doc(hidden)]
    pub fn stepped_since_accepted(&self) -> bool {
        self.is_ideal()
            && self
                .accepted_state
                .is_some_and(|accepted| accepted != self.state)
    }

    /// Whether the switch is ideal: exactly `RON` or `ROFF` by state, with
    /// no transition between them (no `SMOOTH`, no `ON`/`OFF` curve).
    #[inline]
    pub(crate) fn is_ideal(&self) -> bool {
        self.smooth == 0.0 && self.xyce_curve.is_none()
    }

    /// Why the card's transition width cannot describe a switch, if it
    /// cannot: `SMOOTH` is a width, so it is finite and nonnegative.
    #[doc(hidden)]
    pub fn physical_parameter_error(&self) -> Option<&'static str> {
        (!self.smooth.is_finite() || self.smooth < 0.0)
            .then_some("SMOOTH must be finite and nonnegative")
    }

    /// Calculate resistance based on control current and the present state.
    fn calculate_resistance(&self, ictrl: Value) -> Value {
        if self.is_ideal() {
            return ideal_resistance(self.state, self.ron, self.roff);
        }
        let (g, _) = self.control_sensitivity(ictrl);
        1.0 / g.max(1e-30)
    }

    #[inline]
    fn effective_threshold(&self) -> Value {
        if self.ih < 0.0 {
            match self.state {
                SwitchState::Off => self.it - self.ih,
                SwitchState::On => self.it + self.ih,
                SwitchState::Transitioning => self.it,
            }
        } else {
            match self.state {
                SwitchState::Off => self.it + self.ih,
                SwitchState::On => self.it - self.ih,
                SwitchState::Transitioning => self.it,
            }
        }
    }

    /// Evaluate main-branch conductance and its control derivative.
    ///
    /// Returns `(g, dg/dictrl)` for the current hysteresis state. The ideal
    /// switch's conductance is `1/RON` or `1/ROFF` by state alone, with no
    /// control derivative, as `cswload.c` stamps it.
    fn control_sensitivity(&self, ictrl: Value) -> (Value, Value) {
        if self.xyce_curve.is_some() {
            return (
                1.0 / self.current_resistance.max(1.0e-30),
                self.current_dg_dictrl,
            );
        }
        if self.is_ideal() {
            return (ideal_conductance(self.state, self.ron, self.roff), 0.0);
        }

        let it_eff = self.effective_threshold();
        let smooth = self.smooth.max(1e-9);
        let x = (ictrl - it_eff) / smooth;
        let tanh_x = x.tanh();
        let f = 0.5 * (1.0 - tanh_x);

        let log_ron = self.ron.ln();
        let log_roff = self.roff.ln();
        let dlog_r = log_roff - log_ron;
        let log_r = log_ron + dlog_r * f;
        let g = (-log_r).exp();

        let sech2 = 1.0 - tanh_x * tanh_x;
        let df_dictrl = -0.5 * sech2 / smooth;
        let dlogr_dictrl = dlog_r * df_dictrl;
        let dg_dictrl = -g * dlogr_dictrl;

        (g, dg_dictrl)
    }

    /// Update state with hysteresis. As in `cswload.c`, only a positive `IH`
    /// holds the state inside its band; a zero or negative one toggles it on
    /// entering the band.
    fn update_state(&mut self, ictrl: Value) {
        if self.ih <= 0.0 {
            let lower = self.it + self.ih;
            let upper = self.it - self.ih;
            if ictrl > upper {
                self.state = SwitchState::On;
                self.in_hysteresis_band = false;
            } else if ictrl < lower {
                self.state = SwitchState::Off;
                self.in_hysteresis_band = false;
            } else if !self.in_hysteresis_band {
                self.state = match self.state {
                    SwitchState::Off => SwitchState::On,
                    SwitchState::On => SwitchState::Off,
                    SwitchState::Transitioning => SwitchState::Transitioning,
                };
                self.in_hysteresis_band = true;
            }
            return;
        }

        self.in_hysteresis_band = false;
        self.state = self.witness.state(
            (ictrl, self.it + self.ih, self.it - self.ih),
            self.accepted_state,
            self.state,
        );
    }

    fn update_from_solution(&mut self, voltages: &[Value]) {
        let ictrl = if let Some(branch) = self.ctrl_branch {
            if branch > 0 && branch <= voltages.len() {
                voltages[branch - 1]
            } else {
                0.0
            }
        } else {
            0.0
        };

        self.prev_state = self.state;
        self.prev_resistance = self.current_resistance;
        if let Some(curve) = &mut self.xyce_curve {
            let evaluation = curve.evaluate(ictrl, self.ron, self.roff);
            self.state = evaluation.state;
            self.in_hysteresis_band = false;
            self.current_resistance = 1.0 / evaluation.conductance.max(1.0e-30);
            self.current_dg_dictrl = evaluation.dconductance_dcontrol;
        } else {
            self.update_state(ictrl);
            self.current_resistance = self.calculate_resistance(ictrl);
            self.current_dg_dictrl = 0.0;
        }
    }
}

impl NonlinearDevice for CurrentSwitch {
    fn update(&mut self, voltages: &[Value]) {
        if self.initial_load_pending {
            self.initial_load_pending = false;
            self.prev_state = self.state;
            self.prev_resistance = self.current_resistance;
            return;
        }
        self.update_from_solution(voltages);
    }

    fn stamp_nonlinear(
        &self,
        voltages: &[Value],
        matrix: &mut impl MatrixStamper,
        _rhs: &mut [Value],
    ) {
        let vp = if self.node_pos > 0 {
            voltages[self.node_pos - 1]
        } else {
            0.0
        };
        let vn = if self.node_neg > 0 {
            voltages[self.node_neg - 1]
        } else {
            0.0
        };
        let ictrl = if let Some(branch) = self.ctrl_branch {
            if branch > 0 && branch <= voltages.len() {
                voltages[branch - 1]
            } else {
                0.0
            }
        } else {
            0.0
        };
        let vmain = vp - vn;
        let (g, dg_dictrl) = self.control_sensitivity(ictrl);
        let g_ctrl = dg_dictrl * vmain;

        if let Some(row) = self.current_row {
            stamp_switch_current(
                matrix,
                row,
                (self.node_pos, self.node_neg),
                g,
                &[(self.ctrl_branch.unwrap_or(0), g_ctrl)],
                -g_ctrl * ictrl,
            );
            return;
        }

        let i = g * vmain;
        let ieq = i - (g * vp) - (-g * vn) - (g_ctrl * ictrl);

        matrix.stamp(self.node_pos, self.node_pos, g);
        matrix.stamp(self.node_pos, self.node_neg, -g);
        matrix.stamp(self.node_neg, self.node_pos, -g);
        matrix.stamp(self.node_neg, self.node_neg, g);

        if let Some(branch) = self.ctrl_branch {
            matrix.stamp(self.node_pos, branch, g_ctrl);
            matrix.stamp(self.node_neg, branch, -g_ctrl);
        }

        matrix.stamp_rhs(self.node_pos, -ieq);
        matrix.stamp_rhs(self.node_neg, ieq);
    }

    fn is_converged(&self, criteria: NonlinearConvergenceCriteria) -> bool {
        if self.state != self.prev_state {
            return false;
        }

        let tolerance = criteria.voltage_tolerance();
        let denom = self
            .current_resistance
            .abs()
            .max(self.prev_resistance.abs())
            .max(1e-12);
        let rel = (self.current_resistance - self.prev_resistance).abs() / denom;
        rel < tolerance.max(1e-3)
    }
}

//=============================================================================
// Xyce Generic Expression-Controlled Switch
//=============================================================================

/// Xyce generic two-terminal switch:
/// `SW1 p n MODEL [ON|OFF] CONTROL={expr}`.
///
/// CONTROL can read time, fixed analysis-context scalars and solution
/// quantities. The latter contribute to both Newton and small-signal loads.
#[derive(Debug, Clone)]
pub struct GenericSwitch {
    /// Instance name
    pub name: String,
    /// Positive terminal
    pub node_pos: NodeId,
    /// Negative terminal
    pub node_neg: NodeId,

    /// Compiled scalar control expression
    ast: Arc<Expr>,
    pub program: CompiledExpr,
    vm: Vm,
    /// Compiled-expression references mapped to circuit solution indices.
    /// Node indices are zero-based matrix indices; ground is represented by
    /// `None` because its voltage is always zero. Branch indices are likewise
    /// zero-based matrix indices.
    node_bindings: Vec<Option<usize>>,
    branch_bindings: Vec<Option<usize>>,
    node_values: Vec<Value>,
    branch_values: Vec<Value>,
    node_partials: Vec<Value>,
    branch_partials: Vec<Value>,
    time_breakpoints: Vec<Value>,
    temperature: Value,
    gmin: Value,
    expression_dialect: crate::config::ExpressionDialect,

    /// On resistance
    pub ron: Value,
    /// Off resistance
    pub roff: Value,
    /// Control value for fully on
    pub on: Value,
    /// Control value for fully off
    pub off: Value,
    /// Rising hysteresis on threshold
    pub onh: Value,
    /// Falling hysteresis off threshold
    pub offh: Value,
    /// Whether ONH/OFFH semantics are active
    pub hysteresis_enabled: bool,

    /// Xyce `lastStoVector` normalized control state. This is one accepted
    /// timepoint older than `current_state` and is the history level consulted
    /// by the generic-switch hysteresis law.
    last_state: Value,
    /// Xyce `currStoVector` normalized control state from the most recently
    /// accepted timepoint.
    current_state: Value,
    /// Xyce `nextStoVector` candidate produced by the current trial evaluation.
    /// Keeping all three history levels distinct prevents repeated Newton
    /// stamps and rejected steps from consuming hysteresis history.
    trial_state: Value,
    current_conductance: Value,
    /// Terminal voltage times dG/dCONTROL at the current linearization.
    current_control_scale: Value,
    authored_initial_state: Option<SwitchState>,
    initial_load_started: bool,
    initial_load_pending: bool,
}

impl GenericSwitch {
    /// Create a generic switch with Xyce defaults.
    pub fn new(
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        control_expression: &str,
    ) -> Result<Self, String> {
        let ast = parse_expression_strict(control_expression).map_err(|err| {
            format!(
                "Generic switch '{}' has invalid CONTROL expression '{}': {}",
                name, control_expression, err
            )
        })?;
        let time_breakpoints = Self::collect_time_breakpoints(&ast);
        // The program keeps its tree, so the circuit builder can compile it.
        let ast = Arc::new(ast);
        let program = compile_shared(&ast);
        Ok(Self {
            name,
            node_pos,
            node_neg,
            ast,
            program,
            vm: Vm::new(),
            node_bindings: Vec::new(),
            branch_bindings: Vec::new(),
            node_values: Vec::new(),
            branch_values: Vec::new(),
            node_partials: Vec::new(),
            branch_partials: Vec::new(),
            time_breakpoints,
            temperature: crate::constants::kelvin_to_celsius(crate::constants::TEMP_REFERENCE),
            gmin: crate::constants::GMIN,
            expression_dialect: crate::config::ExpressionDialect::Ngspice,
            ron: 1.0,
            roff: 1.0e6,
            on: 1.0,
            off: 0.0,
            onh: 1.0,
            offh: 0.0,
            hysteresis_enabled: false,
            last_state: 0.0,
            current_state: 0.0,
            trial_state: 0.0,
            current_conductance: 1.0e-6,
            current_control_scale: 0.0,
            authored_initial_state: None,
            initial_load_started: false,
            initial_load_pending: false,
        })
    }

    /// Resolve expression references against the final circuit topology.
    ///
    /// Binding is deliberately performed after flattening and ground-reference
    /// normalization, matching behavioral-source expression semantics. A
    /// missing reference is a build error rather than an implicit zero.
    pub fn bind_references<FN, FB>(
        &mut self,
        resolve_node: FN,
        resolve_branch: FB,
    ) -> Result<(), String>
    where
        FN: Fn(&str) -> Option<usize>,
        FB: Fn(&str) -> Option<usize>,
    {
        self.node_bindings = vec![None; self.program.node_map.len()];
        for (name, &local_idx) in &self.program.node_map {
            let resolved = if crate::naming::is_spice_ground_name(name) {
                Some(0usize)
            } else {
                resolve_node(name)
            }
            .ok_or_else(|| {
                format!(
                    "Generic switch '{}' references unknown node '{}'",
                    self.name, name
                )
            })?;
            self.node_bindings[local_idx] = resolved.checked_sub(1);
        }

        self.branch_bindings = vec![None; self.program.branch_map.len()];
        for (name, &local_idx) in &self.program.branch_map {
            let resolved = resolve_branch(name).ok_or_else(|| {
                format!(
                    "Generic switch '{}' references unknown branch source '{}'",
                    self.name, name
                )
            })?;
            self.branch_bindings[local_idx] = Some(resolved);
        }

        self.node_values.resize(self.node_bindings.len(), 0.0);
        self.branch_values.resize(self.branch_bindings.len(), 0.0);
        self.node_partials.resize(self.node_bindings.len(), 0.0);
        self.branch_partials.resize(self.branch_bindings.len(), 0.0);
        Ok(())
    }

    /// Return the zero-based solution columns which the control expression can
    /// couple into the Newton matrix.
    #[doc(hidden)]
    pub fn bound_solution_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.node_bindings
            .iter()
            .chain(self.branch_bindings.iter())
            .filter_map(|binding| *binding)
    }

    /// Time instants where the control expression can change discontinuously.
    pub fn time_breakpoints(&self) -> &[Value] {
        &self.time_breakpoints
    }

    fn collect_time_breakpoints(expr: &Expr) -> Vec<Value> {
        let mut breakpoints = Vec::new();
        Self::collect_time_breakpoints_from_expr(expr, &mut breakpoints);
        breakpoints.retain(|time| time.is_finite() && *time >= 0.0);
        breakpoints.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        breakpoints.dedup_by(|a, b| {
            let scale = a.abs().max(b.abs()).max(1.0);
            (*a - *b).abs() <= scale * 1.0e-12
        });
        breakpoints
    }

    fn collect_time_breakpoints_from_expr(expr: &Expr, breakpoints: &mut Vec<Value>) {
        match expr {
            Expr::Binary { op, left, right } => {
                if matches!(
                    op,
                    BinaryOp::Lt
                        | BinaryOp::Le
                        | BinaryOp::Gt
                        | BinaryOp::Ge
                        | BinaryOp::Eq
                        | BinaryOp::Ne
                ) {
                    Self::push_affine_crossing(left, right, breakpoints);
                }
                Self::collect_time_breakpoints_from_expr(left, breakpoints);
                Self::collect_time_breakpoints_from_expr(right, breakpoints);
            }
            Expr::Unary { operand, .. } => {
                Self::collect_time_breakpoints_from_expr(operand, breakpoints);
            }
            Expr::Function { func, args } => {
                if matches!(
                    func,
                    Function::Stp
                        | Function::Gt0
                        | Function::Lt0
                        | Function::Ge0
                        | Function::Le0
                        | Function::Eq0
                        | Function::Ne0
                ) && let Some(arg) = args.first()
                {
                    Self::push_affine_zero_crossing(arg, breakpoints);
                }
                if matches!(func, Function::Table | Function::Pwl) {
                    Self::collect_table_time_breakpoints(args, breakpoints);
                }
                for arg in args {
                    Self::collect_time_breakpoints_from_expr(arg, breakpoints);
                }
            }
            Expr::Const(_)
            | Expr::NodeVoltage(_)
            | Expr::BranchCurrent(_)
            | Expr::StringLiteral(_)
            | Expr::Time
            | Expr::Frequency
            | Expr::Temperature
            | Expr::ThermalVoltage
            | Expr::Gmin => {}
            Expr::LookupTable { input, table } => {
                if table.transient_breakpoints {
                    Self::collect_lookup_time_breakpoints(input, &table.points, breakpoints);
                }
                Self::collect_time_breakpoints_from_expr(input, breakpoints);
            }
        }
    }

    fn collect_table_time_breakpoints(args: &[Expr], breakpoints: &mut Vec<Value>) {
        let Some((time_scale, time_offset)) = args.first().and_then(Self::affine_time) else {
            return;
        };
        if time_scale.abs() < 1.0e-30 {
            return;
        }
        for pair in args[1..].chunks(2) {
            let Some(Expr::Const(knot)) = pair.first() else {
                continue;
            };
            breakpoints.push((*knot - time_offset) / time_scale);
        }
    }

    fn collect_lookup_time_breakpoints(
        input: &Expr,
        points: &[(Value, Value)],
        breakpoints: &mut Vec<Value>,
    ) {
        let Some((time_scale, time_offset)) = Self::affine_time(input) else {
            return;
        };
        if time_scale.abs() < 1.0e-30 {
            return;
        }
        breakpoints.extend(
            points
                .iter()
                .map(|(knot, _)| (*knot - time_offset) / time_scale),
        );
    }

    fn push_affine_crossing(left: &Expr, right: &Expr, breakpoints: &mut Vec<Value>) {
        let (Some((left_a, left_b)), Some((right_a, right_b))) =
            (Self::affine_time(left), Self::affine_time(right))
        else {
            return;
        };
        let a = left_a - right_a;
        let b = left_b - right_b;
        if a.abs() >= 1.0e-30 {
            breakpoints.push(-b / a);
        }
    }

    fn push_affine_zero_crossing(expr: &Expr, breakpoints: &mut Vec<Value>) {
        let Some((a, b)) = Self::affine_time(expr) else {
            return;
        };
        if a.abs() >= 1.0e-30 {
            breakpoints.push(-b / a);
        }
    }

    fn affine_time(expr: &Expr) -> Option<(Value, Value)> {
        match expr {
            Expr::Const(value) => Some((0.0, *value)),
            Expr::Time => Some((1.0, 0.0)),
            Expr::Unary {
                op: UnaryOp::Neg,
                operand,
            } => {
                let (a, b) = Self::affine_time(operand)?;
                Some((-a, -b))
            }
            Expr::Binary { op, left, right } => {
                let (left_a, left_b) = Self::affine_time(left)?;
                let (right_a, right_b) = Self::affine_time(right)?;
                match op {
                    BinaryOp::Add => Some((left_a + right_a, left_b + right_b)),
                    BinaryOp::Sub => Some((left_a - right_a, left_b - right_b)),
                    BinaryOp::Mul if left_a == 0.0 => Some((right_a * left_b, right_b * left_b)),
                    BinaryOp::Mul if right_a == 0.0 => Some((left_a * right_b, left_b * right_b)),
                    BinaryOp::Div if right_a == 0.0 && right_b.abs() >= 1.0e-30 => {
                        Some((left_a / right_b, left_b / right_b))
                    }
                    _ => None,
                }
            }
            Expr::Unary { .. }
            | Expr::NodeVoltage(_)
            | Expr::BranchCurrent(_)
            | Expr::StringLiteral(_)
            | Expr::Frequency
            | Expr::Temperature
            | Expr::ThermalVoltage
            | Expr::Gmin
            | Expr::Function { .. } => None,
            Expr::LookupTable { .. } => None,
        }
    }

    /// Set model parameters.
    pub fn with_params(mut self, params: &std::collections::HashMap<String, Value>) -> Self {
        self.hysteresis_enabled = params.contains_key("ONH") || params.contains_key("OFFH");
        if let Some(&v) = params.get("RON") {
            self.ron = v;
        }
        if let Some(&v) = params.get("ROFF") {
            self.roff = v;
        }
        if let Some(&v) = params.get("ON") {
            self.on = v;
        }
        if let Some(&v) = params.get("OFF") {
            self.off = v;
        }
        self.onh = params.get("ONH").copied().unwrap_or(self.on);
        self.offh = params.get("OFFH").copied().unwrap_or(self.off);
        self.current_conductance = 1.0 / self.roff;
        self
    }

    /// Whether every scalar required by the Xyce switch law is physical and
    /// directly representable. Values are validated instead of clamped so a
    /// model card can never be simulated with silently altered resistances.
    #[doc(hidden)]
    pub fn physical_parameter_error(&self) -> Option<&'static str> {
        for (name, resistance) in [("RON", self.ron), ("ROFF", self.roff)] {
            if !resistance.is_finite() || resistance <= 0.0 {
                return Some(match name {
                    "RON" => "RON must be finite and positive",
                    _ => "ROFF must be finite and positive",
                });
            }
            let conductance = 1.0 / resistance;
            if !conductance.is_finite() || conductance <= 0.0 {
                return Some(match name {
                    "RON" => "1/RON must be finite and positive",
                    _ => "1/ROFF must be finite and positive",
                });
            }
        }
        for (name, threshold) in [
            ("ON", self.on),
            ("OFF", self.off),
            ("ONH", self.onh),
            ("OFFH", self.offh),
        ] {
            if !threshold.is_finite() {
                return Some(match name {
                    "ON" => "ON must be finite",
                    "OFF" => "OFF must be finite",
                    "ONH" => "ONH must be finite",
                    _ => "OFFH must be finite",
                });
            }
        }
        let transition_spans = [
            ("ON-OFF", self.on - self.off),
            ("ONH-OFF", self.onh - self.off),
            ("ON-OFFH", self.on - self.offh),
        ];
        let reachable_span_count = if self.hysteresis_enabled { 3 } else { 1 };
        for (name, span) in transition_spans.into_iter().take(reachable_span_count) {
            if !span.is_finite() {
                return Some(match name {
                    "ON-OFF" => "ON-OFF must be finite",
                    "ONH-OFF" => "ONH-OFF must be finite",
                    _ => "ON-OFFH must be finite",
                });
            }
        }

        // Xyce 7.10 evaluates a hysteresis-adjusted interpolation state but
        // multiplies the expression derivative by the base dInv in every
        // interpolation branch. Validate the Jacobian it actually stamps.
        let base_span = transition_spans[0].1;
        let log_max_state_slope = self.max_transition_state_slope_log();
        if log_max_state_slope != Value::NEG_INFINITY {
            let log_max_control_slope =
                log_max_state_slope - Self::safe_delta(base_span).abs().ln();
            let max_control_slope = log_max_control_slope.exp();
            if !log_max_control_slope.is_finite()
                || log_max_control_slope > Value::MAX.ln()
                || !max_control_slope.is_finite()
                || max_control_slope <= 0.0
            {
                return Some("maximum |dg/dcontrol| must be finite and representable");
            }
        }
        None
    }

    /// Natural logarithm of the exact maximum `|dg/dstate|` over the Xyce
    /// normalized transition interval. The stationary point is unique after
    /// reflecting it onto `y in [0, 1]` and satisfies
    /// `y = 3/8 * |ln(RON/ROFF)| * (1-y^2)^2`; bounded bisection avoids a
    /// fragile quartic closed form and keeps validation deterministic.
    fn max_transition_state_slope_log(&self) -> Value {
        let ln_ron = self.ron.ln();
        let ln_roff = self.roff.ln();
        let lr = ln_ron - ln_roff;
        let span = lr.abs();
        if span == 0.0 {
            return Value::NEG_INFINITY;
        }

        let mut lower = 0.0;
        let mut upper = 1.0;
        for _ in 0..128 {
            let y = 0.5 * (lower + upper);
            let one_minus_y_squared = 1.0 - y * y;
            let rhs = 0.375 * span * one_minus_y_squared * one_minus_y_squared;
            if y < rhs {
                lower = y;
            } else {
                upper = y;
            }
        }
        let y = 0.5 * (lower + upper);
        let x = -lr.signum() * y;
        let lm = 0.5 * (ln_ron + ln_roff);
        let log_conductance = -lm - 0.75 * lr * x + 0.25 * lr * x * x * x;
        let one_minus_x_squared = 1.0 - x * x;
        log_conductance + (1.5 * span * one_minus_x_squared).ln()
    }

    /// Set initial ON/OFF state.
    pub fn with_initial_state(mut self, state: SwitchState) -> Self {
        self.authored_initial_state = Some(state);
        self.initial_load_started = false;
        self.initial_load_pending = false;
        self.install_initial_state(state);
        self
    }

    fn install_initial_state(&mut self, state: SwitchState) {
        match state {
            SwitchState::On => {
                self.last_state = 1.0;
                self.current_state = 1.0;
                self.trial_state = 1.0;
                self.current_conductance = 1.0 / self.ron;
            }
            SwitchState::Off | SwitchState::Transitioning => {
                self.last_state = 0.0;
                self.current_state = 0.0;
                self.trial_state = 0.0;
                self.current_conductance = 1.0 / self.roff;
            }
        }
    }

    #[doc(hidden)]
    pub fn begin_initial_junction_load(&mut self) {
        if self.initial_load_started {
            return;
        }
        self.initial_load_started = true;
        self.initial_load_pending = true;
        self.install_initial_state(self.authored_initial_state.unwrap_or(SwitchState::Off));
    }

    #[doc(hidden)]
    pub fn initial_load_phase(&self) -> SwitchInitialLoadPhase {
        match (self.initial_load_started, self.initial_load_pending) {
            (false, _) => SwitchInitialLoadPhase::Available,
            (true, true) => SwitchInitialLoadPhase::Pending,
            (true, false) => SwitchInitialLoadPhase::Consumed,
        }
    }

    #[doc(hidden)]
    pub fn retain_initial_load_progress(&mut self, phase: SwitchInitialLoadPhase) {
        if phase <= self.initial_load_phase() {
            return;
        }
        if phase == SwitchInitialLoadPhase::Pending {
            self.initial_load_started = false;
            self.begin_initial_junction_load();
        } else {
            self.initial_load_started = true;
            self.initial_load_pending = false;
        }
    }

    /// Set the fixed analysis context used by the retained CONTROL expression.
    ///
    /// `gmin` is the resolved device-option floor. It intentionally does not
    /// follow nonlinear continuation, whose temporary junction conductance is
    /// a solver aid rather than Xyce's expression-visible `GMIN` option.
    pub fn set_expression_context(
        &mut self,
        temperature: Value,
        gmin: Value,
        expression_dialect: crate::config::ExpressionDialect,
    ) {
        self.temperature = temperature;
        self.gmin = gmin;
        self.expression_dialect = expression_dialect;
    }

    /// Current small-signal conductance.
    pub fn conductance(&self) -> Value {
        self.current_conductance
    }

    /// What the circuit builder compiles of this switch: its control
    /// expression.
    #[doc(hidden)]
    pub fn kernel_programs(&mut self) -> KernelPrograms<'_, CompiledExpr> {
        KernelPrograms {
            name: &self.name,
            dialect: self.expression_dialect,
            // The control's value comes from the VM without opting into
            // IEEE.
            domain: LogarithmDomain::Guarded,
            program: &mut self.program,
            equations: Vec::new(),
        }
    }

    fn refresh_expression_inputs(&mut self, solution: &[Value]) {
        for (idx, binding) in self.node_bindings.iter().enumerate() {
            self.node_values[idx] = binding
                .and_then(|global_idx| solution.get(global_idx).copied())
                .unwrap_or(0.0);
        }
        for (idx, binding) in self.branch_bindings.iter().enumerate() {
            self.branch_values[idx] = binding
                .and_then(|global_idx| solution.get(global_idx).copied())
                .unwrap_or(0.0);
        }
    }

    fn evaluate_control(&mut self, time: Value) -> Value {
        let ctx = Context::transient(&self.node_values, &self.branch_values, time)
            .with_temperature(self.temperature)
            .with_gmin(self.gmin)
            .with_expression_dialect(self.expression_dialect);
        let value = self.vm.execute(&self.program, &ctx);
        if value.is_finite() { value } else { self.off }
    }

    #[inline]
    fn derivative_step(base: Value) -> Value {
        1.0e-9 + 1.0e-6 * base.abs().max(1.0)
    }

    /// Evaluate CONTROL and cache its Jacobian with respect to all bound
    /// solution quantities. The shared behavioral-expression differentiator
    /// handles smooth algebra/functions analytically and this device uses a
    /// bounded central-difference fallback for discontinuous/unsupported
    /// functions, preserving a finite, fail-closed Newton companion.
    fn linearize_control(&mut self, time: Value) -> Value {
        // The value and every partial from the compiled kernel in one call,
        // when one is installed.
        let compiled = if self.program.kernel().is_some() {
            let ctx = Context::transient(&self.node_values, &self.branch_values, time)
                .with_temperature(self.temperature)
                .with_gmin(self.gmin)
                .with_expression_dialect(self.expression_dialect);
            self.vm.execute_linearized(
                &self.program,
                &ctx,
                &mut self.node_partials,
                &mut self.branch_partials,
            )
        } else {
            None
        };
        let f0 = match compiled {
            Some(linearized) if linearized.value.is_finite() => linearized.value,
            Some(_) => self.off,
            None => self.evaluate_control(time),
        };
        let compiled = compiled.map(|linearized| linearized.partials);
        if !f0.is_finite() {
            self.node_partials.fill(0.0);
            self.branch_partials.fill(0.0);
            return self.off;
        }

        for idx in 0..self.node_values.len() {
            let analytic =
                compiled_partial(compiled, self.node_partials[idx], self.expression_dialect)
                    .unwrap_or_else(|| {
                        super::behavioral::compiled_expression_node_partial(
                            &self.ast,
                            &self.program,
                            &self.node_values,
                            &self.branch_values,
                            BehavioralEnvironment {
                                time,
                                frequency: 0.0,
                                temperature: self.temperature,
                                gmin: self.gmin,
                                expression_dialect: self.expression_dialect,
                                // The control expression's value comes from the VM
                                // without opting into IEEE, so its Jacobian keeps
                                // the same guard.
                                logarithm_domain: LogarithmDomain::Guarded,
                            },
                            idx,
                        )
                    });
            self.node_partials[idx] = analytic.unwrap_or_else(|| {
                let base = self.node_values[idx];
                let h = Self::derivative_step(base);
                self.node_values[idx] = base + h;
                let fp = self.evaluate_control(time);
                self.node_values[idx] = base - h;
                let fm = self.evaluate_control(time);
                self.node_values[idx] = base;
                let derivative = if fp.is_finite() && fm.is_finite() {
                    (fp - fm) / (2.0 * h)
                } else if fp.is_finite() {
                    (fp - f0) / h
                } else if fm.is_finite() {
                    (f0 - fm) / h
                } else {
                    0.0
                };
                if derivative.is_finite() {
                    derivative
                } else {
                    0.0
                }
            });
        }

        for idx in 0..self.branch_values.len() {
            let analytic =
                compiled_partial(compiled, self.branch_partials[idx], self.expression_dialect)
                    .unwrap_or_else(|| {
                        super::behavioral::compiled_expression_branch_partial(
                            &self.ast,
                            &self.program,
                            &self.node_values,
                            &self.branch_values,
                            BehavioralEnvironment {
                                time,
                                frequency: 0.0,
                                temperature: self.temperature,
                                gmin: self.gmin,
                                expression_dialect: self.expression_dialect,
                                // The control expression's value comes from the VM
                                // without opting into IEEE, so its Jacobian keeps
                                // the same guard.
                                logarithm_domain: LogarithmDomain::Guarded,
                            },
                            idx,
                        )
                    });
            self.branch_partials[idx] = analytic.unwrap_or_else(|| {
                let base = self.branch_values[idx];
                let h = Self::derivative_step(base);
                self.branch_values[idx] = base + h;
                let fp = self.evaluate_control(time);
                self.branch_values[idx] = base - h;
                let fm = self.evaluate_control(time);
                self.branch_values[idx] = base;
                let derivative = if fp.is_finite() && fm.is_finite() {
                    (fp - fm) / (2.0 * h)
                } else if fp.is_finite() {
                    (fp - f0) / h
                } else if fm.is_finite() {
                    (f0 - fm) / h
                } else {
                    0.0
                };
                if derivative.is_finite() {
                    derivative
                } else {
                    0.0
                }
            });
        }

        f0
    }

    #[inline]
    fn safe_delta(delta: Value) -> Value {
        if delta.abs() >= 1.0e-12 {
            delta
        } else if delta.is_sign_negative() {
            -1.0e-12
        } else {
            1.0e-12
        }
    }

    /// Return conductance and derivative with respect to the normalized
    /// control state. The endpoint derivative is exactly zero because Xyce's
    /// normalized law clamps fully-off/fully-on controls.
    fn interpolated_conductance_with_derivative(
        &self,
        normalized_state: Value,
        control_scale: Value,
    ) -> (Value, Value) {
        let state = normalized_state.clamp(0.0, 1.0);
        if state >= 1.0 {
            return (1.0 / self.ron, 0.0);
        }
        if state <= 0.0 {
            return (1.0 / self.roff, 0.0);
        }

        // Xyce defines these as log(sqrt(RON*ROFF)) and log(RON/ROFF).
        // The algebraically equivalent log-domain form preserves every
        // representable positive endpoint without overflowing/underflowing
        // the intermediate product or quotient.
        let ln_ron = self.ron.ln();
        let ln_roff = self.roff.ln();
        let lm = 0.5 * (ln_ron + ln_roff);
        let lr = ln_ron - ln_roff;
        let x = 2.0 * state - 1.0;
        let log_conductance = -lm - 0.75 * lr * x + 0.25 * lr * x * x * x;
        let conductance = log_conductance.exp();
        let one_minus_x_squared = (1.0 - x * x).max(0.0);
        let derivative_factor = 1.5 * lr * (x * x - 1.0);
        let dconductance_dcontrol = if derivative_factor == 0.0 || control_scale == 0.0 {
            0.0
        } else {
            let magnitude = (log_conductance
                + (1.5 * lr.abs() * one_minus_x_squared).ln()
                + control_scale.abs().ln())
            .exp();
            if derivative_factor.is_sign_negative() == control_scale.is_sign_negative() {
                magnitude
            } else {
                -magnitude
            }
        };
        (conductance, dconductance_dcontrol)
    }

    #[cfg(test)]
    fn conductance_for_control(&mut self, control: Value) -> Value {
        self.conductance_sensitivity_for_control(control).0
    }

    /// Evaluate the Xyce conductance law and its derivative with respect to
    /// the scalar CONTROL value. `trial_state` is updated exactly once for the
    /// evaluated control, so Newton retries retain the same accepted-history
    /// semantics as the legacy time-only path.
    fn conductance_sensitivity_for_control(&mut self, control: Value) -> (Value, Value) {
        let d_inv = 1.0 / Self::safe_delta(self.on - self.off);
        let base_state = (control - self.off) * d_inv;

        if !self.hysteresis_enabled {
            self.trial_state = base_state;
            return self.interpolated_conductance_with_derivative(base_state, d_inv);
        }

        let previous_state = self.last_state;
        let hys_on_state = (control - self.off) / Self::safe_delta(self.onh - self.off);
        let hys_off_state = (control - self.offh) / Self::safe_delta(self.on - self.offh);

        if base_state >= 1.0 || (previous_state >= 1.0 && hys_on_state >= 1.0) {
            // Xyce writes the hysteretic normalization unconditionally in the
            // ON branch, including when the unhysterized control crossed 1.
            self.trial_state = hys_on_state;
            return (1.0 / self.ron, 0.0);
        }

        if base_state <= 0.0 || (previous_state <= 0.0 && hys_off_state <= 0.0) {
            // Xyce likewise writes the hysteretic normalization
            // unconditionally in the OFF branch.
            self.trial_state = hys_off_state;
            return (1.0 / self.roff, 0.0);
        }

        // Differentiate the interval that actually supplied the state.
        let (interpolation_state, inverse_span) = if previous_state <= 0.0 {
            (hys_off_state, 1.0 / Self::safe_delta(self.on - self.offh))
        } else if previous_state >= 1.0 {
            (hys_on_state, 1.0 / Self::safe_delta(self.onh - self.off))
        } else {
            (base_state, d_inv)
        };
        // Xyce writes the unhysterized normalized control to its next store
        // vector in the interpolation branch, even when the conductance uses
        // a hysteresis-adjusted state for this accepted point.
        self.trial_state = base_state;
        self.interpolated_conductance_with_derivative(interpolation_state, inverse_span)
    }

    /// Advance Xyce's three-level store-vector history after an accepted
    /// transient timepoint. Rejected steps and repeated Newton stamps leave
    /// both accepted history levels untouched.
    #[doc(hidden)]
    pub fn accept_transient_step(&mut self) {
        self.last_state = self.current_state;
        self.current_state = self.trial_state;
    }

    /// Seed both accepted store-vector history levels from the operating-point
    /// trial, matching Xyce's `DataStore::setConstantHistory` handoff into
    /// transient analysis.
    #[doc(hidden)]
    pub fn initialize_transient_history(&mut self) {
        self.last_state = self.trial_state;
        self.current_state = self.trial_state;
    }

    /// Return the complete generic-switch transient store state. The first
    /// three entries correspond to Xyce's last/current/next store vectors; the
    /// fourth preserves the accepted-point conductance used by derived-current
    /// traces at a checkpoint seam.
    #[doc(hidden)]
    pub fn transient_store_snapshot(&self) -> [Value; 4] {
        [
            self.last_state,
            self.current_state,
            self.trial_state,
            self.current_conductance,
        ]
    }

    /// Restore a previously validated transient store snapshot.
    #[doc(hidden)]
    pub fn restore_transient_store_snapshot(&mut self, snapshot: [Value; 4]) {
        self.last_state = snapshot[0];
        self.current_state = snapshot[1];
        self.trial_state = snapshot[2];
        self.current_conductance = snapshot[3];
    }

    /// Stamp the switch using the current Newton solution. Solution-dependent
    /// CONTROL expressions are linearized into the same nodal/branch columns
    /// as behavioral sources; time-only controls naturally reduce to the
    /// legacy conductance stamp.
    pub fn stamp_time_dependent_with_solution(
        &mut self,
        time: Value,
        solution: &[Value],
        matrix: &mut impl MatrixStamper,
    ) {
        if self.initial_load_pending {
            self.initial_load_pending = false;
            self.stamp_conductance(self.current_conductance, matrix);
            return;
        }
        self.linearize_current(time, solution);
        self.stamp_linearization(matrix, Some(solution));
    }

    fn linearize_current(&mut self, time: Value, solution: &[Value]) {
        self.refresh_expression_inputs(solution);
        let control = self.linearize_control(time);
        let (g, dg_dcontrol) = self.conductance_sensitivity_for_control(control);
        let voltage = |node: NodeId| {
            node.checked_sub(1)
                .and_then(|index| solution.get(index).copied())
                .unwrap_or(0.0)
        };
        self.current_conductance = g;
        self.current_control_scale =
            (voltage(self.node_pos) - voltage(self.node_neg)) * dg_dcontrol;
    }

    /// Evaluate the physical tangent once per bias, including branch-current
    /// controls. A small-signal read must not advance the hysteresis history.
    pub fn prepare_small_signal_at(&mut self, solution: &[Value]) {
        let trial_state = self.trial_state;
        self.linearize_current(0.0, solution);
        self.trial_state = trial_state;
    }

    /// Stamp only the Jacobian prepared at the operating point.
    pub fn stamp_small_signal_ac(&self, matrix: &mut impl MatrixStamper) {
        self.stamp_linearization(matrix, None);
    }

    fn stamp_linearization(&self, matrix: &mut impl MatrixStamper, solution: Option<&[Value]>) {
        self.stamp_current_conductance(matrix);
        if self.current_control_scale == 0.0 {
            return;
        }

        // I = V * G(c(x)). Its Jacobian is G*dV + V*dG/dc*dc/dx.
        // In Newton's J*x - I the G*V term cancels exactly. An AC
        // perturbation needs the same entries without the bias offset.
        let mut rhs = 0.0;
        let controls = self
            .node_bindings
            .iter()
            .zip(&self.node_partials)
            .chain(self.branch_bindings.iter().zip(&self.branch_partials));
        for (&binding, &partial) in controls {
            if let Some(index) = binding
                && partial != 0.0
            {
                let derivative = self.current_control_scale * partial;
                matrix.stamp(self.node_pos, index + 1, derivative);
                matrix.stamp(self.node_neg, index + 1, -derivative);
                if let Some(x) = solution {
                    rhs += derivative * x.get(index).copied().unwrap_or(0.0);
                }
            }
        }
        if solution.is_some() {
            matrix.stamp_rhs(self.node_pos, rhs);
            matrix.stamp_rhs(self.node_neg, -rhs);
        }
    }

    /// Stamp just the terminal conductance, holding CONTROL constant.
    pub fn stamp_current_conductance(&self, matrix: &mut impl MatrixStamper) {
        self.stamp_conductance(self.current_conductance, matrix);
    }

    fn stamp_conductance(&self, g: Value, matrix: &mut impl MatrixStamper) {
        matrix.stamp(self.node_pos, self.node_pos, g);
        matrix.stamp(self.node_pos, self.node_neg, -g);
        matrix.stamp(self.node_neg, self.node_pos, -g);
        matrix.stamp(self.node_neg, self.node_neg, g);
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use crate::config::ExpressionDialect;
    use crate::device::traits::NonlinearDevice;

    use super::{
        CurrentSwitch, GenericSwitch, SwitchState, VoltageSwitch, ideal_threshold_crossing,
    };

    #[test]
    fn an_ideal_switch_step_is_cut_where_its_control_crosses_the_held_states_threshold() {
        // VT = 0.9, VH = 0.1: an off switch turns on above 1.0, an on one off
        // below 0.8.
        let cut = |held, from, to| ideal_threshold_crossing(held, 0.9, 0.1, from, to);
        let near = |fraction: Option<f64>, expected: f64| {
            fraction.is_some_and(|fraction| (fraction - expected).abs() <= 1.0e-12)
        };
        assert!(near(cut(SwitchState::Off, 0.0, 2.0), 0.5));
        assert!(near(cut(SwitchState::On, 2.0, 0.0), 0.6));
        // The held state's own threshold only, and only in its direction.
        assert_eq!(cut(SwitchState::On, 0.0, 2.0), None);
        assert_eq!(cut(SwitchState::Off, 2.0, 0.0), None);
        assert_eq!(cut(SwitchState::Off, 0.0, 0.95), None);
        // A step that ends on the level does not cross it.
        assert_eq!(cut(SwitchState::Off, 0.0, 0.9 + 0.1), None);
        // A negative band toggles at the first of its two edges.
        assert!(near(
            ideal_threshold_crossing(SwitchState::Off, 0.9, -0.1, 0.0, 1.6),
            0.5
        ));
    }

    #[test]
    fn generic_switch_extracts_time_control_breakpoints() {
        let switch = GenericSwitch::new("sw1".to_string(), 1, 0, "if(time>2u,1,stp(time-3u))")
            .expect("valid generic switch expression");

        assert_eq!(switch.time_breakpoints().len(), 2);
        assert!((switch.time_breakpoints()[0] - 2.0e-6).abs() < 1.0e-18);
        assert!((switch.time_breakpoints()[1] - 3.0e-6).abs() < 1.0e-18);
    }

    #[test]
    fn generic_switch_evaluates_runtime_specials_in_resolved_context() {
        let mut switch = GenericSwitch::new("sw1".to_string(), 1, 0, "TEMP + VT + GMIN")
            .expect("runtime-special CONTROL expression parses");
        switch.set_expression_context(80.0, 2.5e-8, ExpressionDialect::Xyce);

        let expected = 80.0
            + crate::constants::thermal_voltage(crate::constants::celsius_to_kelvin(80.0))
            + 2.5e-8;
        let actual = switch.evaluate_control(0.0);
        assert!(
            (actual - expected).abs() < 1.0e-14,
            "{actual} != {expected}"
        );
    }

    #[test]
    fn generic_switch_preserves_extreme_representable_resistances() {
        let params = std::collections::HashMap::from([
            ("RON".to_string(), 1.0e-300),
            ("ROFF".to_string(), 1.0e300),
        ]);
        let mut switch = GenericSwitch::new("sw1".to_string(), 1, 0, "1")
            .expect("valid generic switch expression")
            .with_params(&params);

        assert_eq!(switch.ron.to_bits(), 1.0e-300_f64.to_bits());
        assert_eq!(switch.roff.to_bits(), 1.0e300_f64.to_bits());
        assert_eq!(switch.physical_parameter_error(), None);
        assert!((switch.conductance_for_control(0.0) / 1.0e-300 - 1.0).abs() < 1.0e-15);
        assert!((switch.conductance_for_control(1.0) / 1.0e300 - 1.0).abs() < 1.0e-15);
        assert!(switch.conductance_for_control(0.5).is_finite());
    }

    #[test]
    fn generic_switch_rejects_nonrepresentable_reciprocal_without_clamping() {
        let params = std::collections::HashMap::from([("RON".to_string(), 1.0e-320)]);
        let switch = GenericSwitch::new("sw1".to_string(), 1, 0, "1")
            .expect("valid generic switch expression")
            .with_params(&params);

        assert_eq!(switch.ron.to_bits(), 1.0e-320_f64.to_bits());
        assert_eq!(
            switch.physical_parameter_error(),
            Some("1/RON must be finite and positive")
        );
    }

    #[test]
    fn generic_switch_rejects_nonrepresentable_control_slope() {
        let params = std::collections::HashMap::from([
            ("RON".to_string(), 1.0e-304),
            ("ROFF".to_string(), 1.0),
            ("ON".to_string(), 1.0e-3),
            ("OFF".to_string(), 0.0),
        ]);
        let switch = GenericSwitch::new("sw1".to_string(), 1, 0, "1")
            .expect("valid generic switch expression")
            .with_params(&params);

        let log_max_state_slope = switch.max_transition_state_slope_log();
        assert!(log_max_state_slope < f64::MAX.ln());
        assert!(log_max_state_slope - 1.0e-3_f64.ln() > f64::MAX.ln());
        assert_eq!(
            switch.physical_parameter_error(),
            Some("maximum |dg/dcontrol| must be finite and representable")
        );
    }

    #[test]
    fn generic_switch_rejects_nonfinite_threshold_span() {
        let params = std::collections::HashMap::from([
            ("ON".to_string(), f64::MAX),
            ("OFF".to_string(), -f64::MAX),
        ]);
        let switch = GenericSwitch::new("sw1".to_string(), 1, 0, "1")
            .expect("valid generic switch expression")
            .with_params(&params);

        assert_eq!(
            switch.physical_parameter_error(),
            Some("ON-OFF must be finite")
        );
    }

    #[test]
    fn generic_switch_hysteresis_differentiates_the_active_interval() {
        let params = std::collections::HashMap::from([
            ("ON".to_string(), 1.0),
            ("ONH".to_string(), 0.55),
            ("OFF".to_string(), 0.0),
            ("OFFH".to_string(), 0.25),
        ]);
        for (initial, control) in [(SwitchState::Off, 0.625), (SwitchState::On, 0.275)] {
            let mut switch = GenericSwitch::new("S1".to_string(), 1, 0, "1")
                .unwrap()
                .with_params(&params)
                .with_initial_state(initial);
            let (_, slope) = switch.conductance_sensitivity_for_control(control);
            let h = 1e-6;
            let difference = (switch.conductance_for_control(control + h)
                - switch.conductance_for_control(control - h))
                / (2.0 * h);
            assert!((slope / difference - 1.0).abs() < 1e-8);
        }
    }

    #[test]
    fn generic_switch_hysteresis_keeps_xyce_branch_during_partial_transition() {
        let params = std::collections::HashMap::from([
            ("ON".to_string(), 1.0),
            ("ONH".to_string(), 0.55),
            ("OFF".to_string(), 0.0),
            ("OFFH".to_string(), 0.25),
            ("RON".to_string(), 1.0),
            ("ROFF".to_string(), 100.0),
        ]);
        let mut switch = GenericSwitch::new("sw1".to_string(), 1, 0, "1")
            .expect("valid generic switch expression")
            .with_params(&params)
            .with_initial_state(SwitchState::Off);

        let rising_g = switch.conductance_for_control(0.269_311_698);
        assert!((rising_g - 0.010_090_431_945).abs() < 1.0e-12);
        assert!((switch.conductance_for_control(0.269_311_698) - rising_g).abs() < 1.0e-15);
        switch.accept_transient_step();

        // Xyce's hysteresis decision reads lastStoVector, not currStoVector,
        // so the held-off curve remains active for one more accepted point.
        let second_rising_g = switch.conductance_for_control(0.274_889_451);
        assert!((second_rising_g - 0.010_149_897_256).abs() < 1.0e-12);
        switch.accept_transient_step();

        assert!((switch.conductance_for_control(1.0) - 1.0).abs() < 1.0e-15);
        switch.accept_transient_step();
        assert!((switch.conductance_for_control(1.0) - 1.0).abs() < 1.0e-15);
        switch.accept_transient_step();
        assert!((switch.conductance_for_control(0.562_116_094) - 1.0).abs() < 1.0e-15);
        switch.accept_transient_step();

        let falling_g = switch.conductance_for_control(0.381_041_069);
        assert!((falling_g - 0.354_599_436_328).abs() < 1.0e-12);

        let held_falling_g = switch.conductance_for_control(0.381_041_069);
        assert!((held_falling_g - 0.354_599_436_328).abs() < 1.0e-12);
        switch.accept_transient_step();

        let second_held_falling_g = switch.conductance_for_control(0.381_041_069);
        assert!((second_held_falling_g - 0.354_599_436_328).abs() < 1.0e-12);
        switch.accept_transient_step();

        let base_falling_g = switch.conductance_for_control(0.381_041_069);
        assert!((base_falling_g - 0.044_653_639_971).abs() < 1.0e-12);
    }

    #[test]
    fn voltage_switch_negative_vh_uses_ngspice_inverted_hysteresis_band() {
        let mut switch = VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0)
            .with_thresholds(0.0, -0.5)
            .with_resistances(1.0, 1.0e6)
            .with_initial_state(SwitchState::Off);

        switch.update(&[0.0, -1.0]);
        assert_eq!(switch.state(), SwitchState::Off);

        switch.update(&[0.0, 0.0]);

        assert_eq!(switch.state(), SwitchState::On);
        assert!(
            switch.resistance() < 10.0,
            "negative VH should enter the on side of the inverted hysteresis band; resistance={}",
            switch.resistance()
        );

        switch.update(&[0.0, 0.0]);
        assert_eq!(switch.state(), SwitchState::On);
    }

    #[test]
    fn voltage_switch_preserves_extreme_representable_parameters() {
        let params = std::collections::HashMap::from([
            ("RON".to_string(), 1.0e-300),
            ("ROFF".to_string(), 1.0e300),
            ("SMOOTH".to_string(), 1.0e-8),
        ]);
        let switch = VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0).with_params(&params);

        assert_eq!(switch.ron, 1.0e-300);
        assert_eq!(switch.roff, 1.0e300);
        assert_eq!(switch.smooth, 1.0e-8);
        assert_eq!(switch.physical_parameter_error(), None);

        let h = 0.5 * (switch.roff.ln() - switch.ron.ln()).abs();
        let x_at_maximum = h / (h.hypot(1.0) + 1.0);
        let x_at_maximum = x_at_maximum.atanh();
        let (_, maximum_derivative) =
            switch.control_sensitivity(switch.vt + switch.smooth * x_at_maximum);
        let expected_maximum_derivative = switch.max_transition_slope_log().exp();
        assert!(maximum_derivative.is_finite());
        assert!(
            (maximum_derivative - expected_maximum_derivative).abs()
                <= 1.0e-12 * expected_maximum_derivative
        );

        let (on, on_derivative) = switch.control_sensitivity(1.0);
        let (off, off_derivative) = switch.control_sensitivity(-1.0);
        assert!((on - 1.0e300).abs() <= 1.0e-12 * 1.0e300);
        assert!((off - 1.0e-300).abs() <= 1.0e-12 * 1.0e-300);
        assert_eq!(on_derivative, 0.0);
        assert_eq!(off_derivative, 0.0);
    }

    #[test]
    fn voltage_switch_rejects_nonrepresentable_reciprocals_without_clamping() {
        let switch =
            VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0).with_resistances(1.0e-320, 1.0);
        assert_eq!(switch.ron, 1.0e-320);
        assert_eq!(
            switch.physical_parameter_error(),
            Some("1/RON must be finite and positive")
        );
        let (conductance, derivative) = switch.control_sensitivity(0.0);
        assert!(conductance.is_nan());
        assert!(derivative.is_nan());
    }

    #[test]
    fn voltage_switch_rejects_nonrepresentable_transition_slope() {
        let params = std::collections::HashMap::from([
            ("RON".to_string(), 1.0e-300),
            ("ROFF".to_string(), 1.0e300),
            ("SMOOTH".to_string(), 1.0e-300),
        ]);
        let switch = VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0).with_params(&params);

        assert!(switch.max_transition_slope_log() > f64::MAX.ln());
        assert_eq!(
            switch.physical_parameter_error(),
            Some("maximum |dg/dVctrl| must be finite and representable")
        );
        let (conductance, derivative) = switch.control_sensitivity(0.0);
        assert!(conductance.is_nan());
        assert!(derivative.is_nan());
    }

    #[test]
    fn voltage_switch_rejects_exact_peak_when_endpoint_span_bound_would_pass() {
        let params = std::collections::HashMap::from([
            ("RON".to_string(), 1.0e-300),
            ("ROFF".to_string(), 1.0e300),
            ("SMOOTH".to_string(), 3.5e-9),
        ]);
        let switch = VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0).with_params(&params);

        let old_endpoint_span_bound =
            0.5 * ((1.0 / switch.ron) - (1.0 / switch.roff)).abs() / switch.smooth;
        assert!(old_endpoint_span_bound.is_finite());
        assert!(switch.max_transition_slope_log() > f64::MAX.ln());
        assert_eq!(
            switch.physical_parameter_error(),
            Some("maximum |dg/dVctrl| must be finite and representable")
        );
    }

    #[test]
    fn voltage_switch_rejects_transition_slope_underflow() {
        let params = std::collections::HashMap::from([
            ("RON".to_string(), 1.0),
            ("ROFF".to_string(), 1.000_000_000_000_000_2),
            ("SMOOTH".to_string(), 1.0e308),
        ]);
        let switch = VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0).with_params(&params);

        assert_eq!(switch.max_transition_slope_log().exp(), 0.0);
        assert_eq!(
            switch.physical_parameter_error(),
            Some("maximum |dg/dVctrl| must be finite and representable")
        );
    }

    /// `SWtrunc`'s law (`sw/swtrunc.c`) with a finer margin: a control
    /// closing on the threshold that would change the state may cover three
    /// quarters of the remaining distance plus a thousandth of `|VT| + |VH|`
    /// (of 1 V for a narrower band) in the next step; receding or past it,
    /// no limit.
    #[test]
    fn ideal_voltage_switch_limits_the_step_that_closes_on_its_threshold() {
        let switch = VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0)
            .with_thresholds(2.0, 0.5)
            .with_resistances(1.0, 1.0e6)
            .with_initial_state(SwitchState::Off);
        let dt = 1.0e-9;
        // Off, rising from 1.5 V to 2.0 V toward VT + VH = 2.5 V.
        let limit = switch
            .threshold_approach_step_limit(&[0.0, 1.5], &[0.0, 2.0], dt)
            .expect("an off switch closing on VT + VH is limited");
        assert_eq!(
            limit.to_bits(),
            ((0.5 * 0.75 + 1.0e-3 * 2.5) / 0.5 * dt).to_bits()
        );
        // Off and falling: nothing to resolve.
        assert_eq!(
            switch.threshold_approach_step_limit(&[0.0, 2.0], &[0.0, 1.5], dt),
            None
        );

        let on = VoltageSwitch::new("s2".to_string(), 1, 0, 2, 0)
            .with_thresholds(2.0, 0.5)
            .with_resistances(1.0, 1.0e6)
            .with_initial_state(SwitchState::On);
        // On, falling from 2.5 V to 2.0 V toward VT - VH = 1.5 V.
        let limit = on
            .threshold_approach_step_limit(&[0.0, 2.5], &[0.0, 2.0], dt)
            .expect("an on switch closing on VT - VH is limited");
        assert_eq!(
            limit.to_bits(),
            ((-0.5 * 0.75 - 1.0e-3 * 2.5) / -0.5 * dt).to_bits()
        );

        // A band narrower than 1 V keeps a 1 mV margin.
        let narrow = VoltageSwitch::new("s4".to_string(), 1, 0, 2, 0)
            .with_thresholds(0.25, 0.25)
            .with_resistances(1.0, 1.0e6)
            .with_initial_state(SwitchState::Off);
        let limit = narrow
            .threshold_approach_step_limit(&[0.0, 0.0], &[0.0, 0.25], dt)
            .expect("an off switch closing on VT + VH is limited");
        assert_eq!(
            limit.to_bits(),
            ((0.25 * 0.75 + 1.0e-3) / 0.25 * dt).to_bits()
        );

        // A current switch's band is in amperes: on, falling from 4.5 mA to
        // 4.25 mA toward IT - IH = 4 mA, with a margin of 6 µA.
        let mut current = CurrentSwitch::new("w1".to_string(), 1, 0, "v1".to_string())
            .with_thresholds(5.0e-3, 1.0e-3)
            .with_resistances(1.0, 1.0e6)
            .with_initial_state(SwitchState::On);
        current.set_ctrl_branch(2);
        let limit = current
            .threshold_approach_step_limit(&[0.0, 4.5e-3], &[0.0, 4.25e-3], dt)
            .expect("an on switch closing on IT - IH is limited");
        let expected = (0.25e-3 * 0.75 + 6.0e-6) / 0.25e-3 * dt;
        assert!((limit - expected).abs() <= 1.0e-12 * expected);

        // A SMOOTH switch has no instant to resolve.
        let params = std::collections::HashMap::from([("SMOOTH".to_string(), 0.1)]);
        let smooth = VoltageSwitch::new("s3".to_string(), 1, 0, 2, 0)
            .with_params(&params)
            .with_thresholds(2.0, 0.5);
        assert_eq!(
            smooth.threshold_approach_step_limit(&[0.0, 1.5], &[0.0, 2.0], dt),
            None
        );
    }

    #[test]
    fn voltage_switch_law_follows_parameters_written_after_an_evaluation() {
        let fresh = |ron: f64, roff: f64, vt: f64, vh: f64, smooth: f64| {
            let mut switch = VoltageSwitch::new("s1".to_string(), 1, 0, 2, 0)
                .with_thresholds(vt, vh)
                .with_resistances(ron, roff);
            switch.smooth = smooth;
            switch
        };
        let bits = |(g, dg): (f64, f64)| (g.to_bits(), dg.to_bits());
        let mut switch = fresh(1.0, 1.0e6, 0.5, 0.0, 0.01);
        let control = 0.503;
        assert_eq!(
            bits(switch.control_sensitivity(control)),
            bits(fresh(1.0, 1.0e6, 0.5, 0.0, 0.01).control_sensitivity(control))
        );

        // Each public parameter, written in place after the law has run, is
        // what the next evaluation uses.
        switch.roff = 1.0e3;
        assert_eq!(
            bits(switch.control_sensitivity(control)),
            bits(fresh(1.0, 1.0e3, 0.5, 0.0, 0.01).control_sensitivity(control))
        );
        switch.ron = 10.0;
        switch.vt = 0.49;
        switch.vh = 0.02;
        switch.smooth = 0.02;
        assert_eq!(
            bits(switch.control_sensitivity(control)),
            bits(fresh(10.0, 1.0e3, 0.49, 0.02, 0.02).control_sensitivity(control))
        );

        // An invalid value refuses the law, and the valid value restores it.
        switch.ron = 1.0e-320;
        let (conductance, derivative) = switch.control_sensitivity(control);
        assert!(conductance.is_nan() && derivative.is_nan());
        switch.ron = 10.0;
        assert_eq!(
            bits(switch.control_sensitivity(control)),
            bits(fresh(10.0, 1.0e3, 0.49, 0.02, 0.02).control_sensitivity(control))
        );

        // A zero SMOOTH written in place selects the ideal law, whose
        // validation (no transition slope) and resistance come from the same
        // keyed check; a negative one refuses it, and SMOOTH back restores
        // the smooth law.
        switch.smooth = 0.0;
        let ideal = fresh(10.0, 1.0e3, 0.49, 0.02, 0.0);
        assert_eq!(
            bits(switch.control_sensitivity(control)),
            bits(ideal.control_sensitivity(control))
        );
        assert_eq!(
            switch.calculate_resistance(control).to_bits(),
            ideal.calculate_resistance(control).to_bits()
        );
        switch.smooth = -0.1;
        let (conductance, derivative) = switch.control_sensitivity(control);
        assert!(conductance.is_nan() && derivative.is_nan());
        assert!(switch.calculate_resistance(control).is_nan());
        switch.smooth = 0.02;
        assert_eq!(
            bits(switch.control_sensitivity(control)),
            bits(fresh(10.0, 1.0e3, 0.49, 0.02, 0.02).control_sensitivity(control))
        );
    }

    #[test]
    fn current_switch_negative_ih_uses_ngspice_inverted_hysteresis_band() {
        let mut switch = CurrentSwitch::new("w1".to_string(), 1, 0, "vctrl".to_string())
            .with_thresholds(0.0, -0.5)
            .with_resistances(1.0, 1.0e6)
            .with_initial_state(SwitchState::Off);
        switch.set_ctrl_branch(2);

        switch.update(&[0.0, -1.0]);
        assert_eq!(switch.state(), SwitchState::Off);

        switch.update(&[0.0, 0.0]);

        assert_eq!(switch.state(), SwitchState::On);
        assert!(
            switch.resistance() < 10.0,
            "negative IH should enter the on side of the inverted hysteresis band; resistance={}",
            switch.resistance()
        );

        switch.update(&[0.0, 0.0]);
        assert_eq!(switch.state(), SwitchState::On);
    }
}
