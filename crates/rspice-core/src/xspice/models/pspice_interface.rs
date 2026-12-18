//! PSpice's digital/analog interface devices.
//!
//! PSpice joins its digital simulation to the analog one through two
//! devices, which its AtoD and DtoA interface subcircuits are built from
//! (PSpice Reference Guide, "Digital/analog interface devices"):
//!
//! - the **N device** (`DINPUT` card), [`PspiceDInput`]: a digital net drives
//!   an analog node through one resistor to a low level node and one to a
//!   high level node, each with a capacitor beside it. Each state the card
//!   names has its own two resistances, and on a change of state both move
//!   exponentially from their present values to the new state's over the new
//!   state's switching time;
//! - the **O device** (`DOUTPUT` card), [`PspiceDOutput`]: an analog node,
//!   loaded by a resistor and a capacitor to its reference node, is read onto
//!   a digital net. Each state the card names has a voltage range. The state
//!   holds while the voltage stays in its range; otherwise the next state
//!   whose range holds the voltage, searching forward from the present one and
//!   wrapping from S19 to S0, is the new one. That circular search is how a
//!   card models hysteresis.
//!
//! RSpice's digital nets carry 0, 1, X and Z. PSpice's R and F, the
//! ambiguity of a rising and a falling edge, are not modelled: an O device
//! entering an R or F state leaves its net at the level it had, as the
//! circular search would keep it, so the net changes when the voltage
//! reaches the range of the state the edge is heading for. An N device has
//! no R or F to be sent.

use super::digital_output::{
    DigitalOutputStateSlots, DigitalRail, DigitalRails, OutputResistances, rail_port,
    stamp_output_stage,
};
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, DigitalStrength, DigitalValue, EvaluationPhase,
    ParamSpec, PortDirection, PortSpec, PortType,
};
use crate::{Complex64, Value};

/// The states a `DINPUT` or `DOUTPUT` card may name, S0 to S19.
const CARD_STATES: usize = 20;
/// The least resistance a state's resistor takes, so a zero on the card is a
/// very strong drive rather than a division by zero.
const RESISTANCE_MIN: Value = 1.0e-12;

/// What one state of an interface card stands for: PSpice's state names, as
/// a digital net carries them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Zero,
    One,
    Unknown,
    HighZ,
    Rising,
    Falling,
    /// A name PSpice's digital simulation never sends, such as `?`.
    Other,
}

impl Level {
    fn named(name: &str) -> Self {
        match name.trim().to_ascii_uppercase().as_str() {
            "0" => Self::Zero,
            "1" => Self::One,
            "X" => Self::Unknown,
            "Z" => Self::HighZ,
            "R" => Self::Rising,
            "F" => Self::Falling,
            _ => Self::Other,
        }
    }

    /// The level a digital net's value is.
    fn of(value: DigitalValue) -> Self {
        if value.strength == DigitalStrength::HighZ || value.state.is_high_z() {
            Self::HighZ
        } else if value.state.is_high() {
            Self::One
        } else if value.state.is_low() {
            Self::Zero
        } else {
            Self::Unknown
        }
    }

    /// The value a digital net takes in this state, or `None` for R and F,
    /// which leave the net as it was.
    fn value(self) -> Option<DigitalValue> {
        match self {
            Self::Zero => Some(DigitalValue::zero()),
            Self::One => Some(DigitalValue::one()),
            Self::HighZ => Some(DigitalValue::high_z()),
            Self::Rising | Self::Falling => None,
            Self::Unknown | Self::Other => Some(DigitalValue::unknown()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::Unknown => "X",
            Self::HighZ => "Z",
            Self::Rising => "R",
            Self::Falling => "F",
            Self::Other => "?",
        }
    }
}

/// The name a card gives state `index`, read as a [`Level`].
fn state_level(ctx: &CmContext, index: usize) -> Option<Level> {
    ctx.string_param(&format!("s{index}name"))
        .filter(|name| !name.trim().is_empty())
        .map(Level::named)
}

fn positive_or_zero(ctx: &CmContext, name: &str) -> CmResult<Value> {
    let value = ctx.param_or(name, 0.0);
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("must be a non-negative number, got {value}"),
        })
    }
}

fn interface_port(name: &str, description: &str) -> PortSpec {
    PortSpec {
        name: name.to_string(),
        direction: PortDirection::InOut,
        default_type: PortType::Conductance,
        allowed_types: vec![PortType::Conductance, PortType::DifferentialConductance],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: description.to_string(),
    }
}

/// One state of a `DINPUT` card.
#[derive(Debug, Clone, Copy)]
struct DriveState {
    level: Level,
    tsw: Value,
    rlo: Value,
    rhi: Value,
}

/// A `DINPUT` card, read once per instance.
#[derive(Debug, Clone, Copy)]
struct DriveCard {
    states: [Option<DriveState>; CARD_STATES],
    clo: Value,
    chi: Value,
    /// The state `IS=` holds the device in until its net first changes.
    initial: Option<usize>,
}

impl DriveCard {
    fn read(ctx: &CmContext) -> CmResult<Self> {
        let mut states = [None; CARD_STATES];
        for (index, slot) in states.iter_mut().enumerate() {
            let Some(level) = state_level(ctx, index) else {
                continue;
            };
            let value = |field: &str| ctx.param_or(&format!("s{index}{field}"), f64::NAN);
            let (tsw, rlo, rhi) = (value("tsw"), value("rlo"), value("rhi"));
            // PSpice models a state only when its card gives the name, the
            // switching time and both resistances.
            if [tsw, rlo, rhi].iter().any(|value| !value.is_finite()) {
                continue;
            }
            if tsw < 0.0 || rlo < 0.0 || rhi < 0.0 {
                return Err(CmError::InvalidParameter {
                    name: format!("s{index}tsw"),
                    message: format!(
                        "DINPUT state S{index} needs a non-negative switching time and \
                         resistances"
                    ),
                });
            }
            *slot = Some(DriveState {
                level,
                tsw,
                rlo: rlo.max(RESISTANCE_MIN),
                rhi: rhi.max(RESISTANCE_MIN),
            });
        }
        let initial = match ctx
            .string_param("is")
            .filter(|name| !name.trim().is_empty())
        {
            None => None,
            Some(name) => {
                let level = Level::named(name);
                Some(
                    states
                        .iter()
                        .position(|state| state.is_some_and(|state| state.level == level))
                        .ok_or_else(|| CmError::InvalidParameter {
                            name: "is".to_string(),
                            message: format!(
                                "IS={name} names a state the DINPUT card does not model"
                            ),
                        })?,
                )
            }
        };
        Ok(Self {
            states,
            clo: positive_or_zero(ctx, "clo")?,
            chi: positive_or_zero(ctx, "chi")?,
            initial,
        })
    }

    fn state(&self, index: usize) -> Option<DriveState> {
        self.states.get(index).copied().flatten()
    }

    /// The first state the card models.
    fn first(&self) -> Option<usize> {
        self.states.iter().position(Option::is_some)
    }

    /// The first state the card models for `level`.
    fn index_of(&self, level: Level) -> Option<usize> {
        self.states
            .iter()
            .position(|state| state.is_some_and(|state| state.level == level))
    }
}

/// The resistances a drive moving from `from` toward `to` since `start`
/// has at `time`: each moves exponentially, so its logarithm moves linearly,
/// and reaches the new state's value after `tsw`.
fn drive_resistances(
    from: OutputResistances,
    to: DriveState,
    start: Value,
    time: Value,
) -> OutputResistances {
    let progress = if to.tsw <= 0.0 {
        1.0
    } else {
        ((time - start) / to.tsw).clamp(0.0, 1.0)
    };
    let toward = |from: Value, to: Value| {
        if progress >= 1.0 || !from.is_finite() || from <= 0.0 {
            to
        } else {
            from * (to / from).powf(progress)
        }
    };
    OutputResistances {
        low: toward(from.low, to.rlo),
        high: toward(from.high, to.rhi),
    }
}

/// PSpice's N device: a digital net driving an analog node through a
/// state-dependent resistor to each of a low and a high level node.
///
/// Ports, in PSpice's order after the digital net: `d` the digital net the
/// device reads (its `DGTLNET`), `a` the interface node, `lo` and `hi` the
/// low and high level nodes.
#[derive(Debug, Default)]
pub struct PspiceDInput;

impl PspiceDInput {
    /// The state the drive is heading for, as a card index.
    const TARGET: usize = 0;
    /// When the drive set off for it.
    const START: usize = 1;
    /// The resistances it set off from.
    const FROM_LOW: usize = 2;
    const FROM_HIGH: usize = 3;
    /// Whether the net has changed from its value at time zero, so `IS=` no
    /// longer holds.
    const RELEASED: usize = 4;
    /// The net's level at time zero, as a [`Level`] index.
    const NET_AT_ZERO: usize = 5;
    const OUTPUT_SLOTS: usize = 6;
    const STATE_COUNT: usize = Self::OUTPUT_SLOTS + 6;

    fn slots() -> DigitalOutputStateSlots {
        DigitalOutputStateSlots {
            previous_low_voltage_state: Self::OUTPUT_SLOTS,
            previous_high_voltage_state: Self::OUTPUT_SLOTS + 1,
            previous_previous_low_voltage_state: Self::OUTPUT_SLOTS + 2,
            previous_previous_high_voltage_state: Self::OUTPUT_SLOTS + 3,
            previous_low_current_state: Self::OUTPUT_SLOTS + 4,
            previous_high_current_state: Self::OUTPUT_SLOTS + 5,
        }
    }

    fn card(ctx: &CmContext) -> CmResult<DriveCard> {
        ctx.prepared(DriveCard::read)
    }

    fn rails(ctx: &CmContext) -> DigitalRails {
        let rail = |port: &'static str| DigitalRail::Node {
            port,
            pair: ctx.port_node_pair(port).unwrap_or((0, 0)),
        };
        DigitalRails {
            low: rail("lo"),
            high: rail("hi"),
            reference: rail("lo"),
        }
    }

    /// The card state the net's present value selects, or the `IS=` state
    /// while the net still holds its time-zero value.
    fn wanted_state(ctx: &CmContext, card: &DriveCard) -> CmResult<usize> {
        let level = ctx.input_digital("d").map_or(Level::Unknown, Level::of);
        if let Some(initial) = card.initial {
            let at_zero = ctx.state_prev(Self::NET_AT_ZERO);
            let released = ctx.state_prev(Self::RELEASED) > 0.5;
            let holds = ctx.is_dc_operating_point()
                || ctx.time == 0.0
                || (!released && at_zero == level as u8 as Value);
            if holds {
                return Ok(initial);
            }
        }
        // The bias point's iterations may read a net its drivers have not
        // settled yet; only the solved circuit's state must be one the card
        // models.
        let settling = ctx
            .is_dc_operating_point()
            .then(|| card.index_of(Level::Unknown).or_else(|| card.first()))
            .flatten();
        card.index_of(level).or(settling).ok_or_else(|| {
            CmError::EvaluationError(format!(
                "its digital net sent state {} at {:e} s, which its DINPUT card does not \
                 model; PSpice stops the simulation there",
                level.label(),
                ctx.time
            ))
        })
    }
}

impl CodeModel for PspiceDInput {
    fn name(&self) -> &str {
        "dinput"
    }

    fn description(&self) -> &str {
        "PSpice N device: a digital net driving an analog node through state resistors"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::input("d", PortType::Digital)
                    .with_description("The digital net the device reads (DGTLNET)"),
                interface_port("a", "Interface node the device drives"),
                rail_port("lo", "Low level node"),
                rail_port("hi", "High level node"),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            let mut params = vec![
                ParamSpec::real("clo", 0.0),
                ParamSpec::real("chi", 0.0),
                ParamSpec::string("is", ""),
            ];
            for index in 0..CARD_STATES {
                params.push(ParamSpec::string(format!("s{index}name"), ""));
                for field in ["tsw", "rlo", "rhi"] {
                    params.push(ParamSpec::real(format!("s{index}{field}"), f64::NAN));
                }
            }
            params
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        Self::card(ctx)?;
        ctx.allocate_states(Self::STATE_COUNT);
        ctx.set_initial_state(Self::TARGET, -1.0);
        ctx.set_initial_state(Self::START, 0.0);
        ctx.set_initial_state(Self::FROM_LOW, f64::NAN);
        ctx.set_initial_state(Self::FROM_HIGH, f64::NAN);
        ctx.set_initial_state(Self::RELEASED, 0.0);
        ctx.set_initial_state(Self::NET_AT_ZERO, -1.0);
        let slots = Self::slots();
        for slot in [
            slots.previous_low_voltage_state,
            slots.previous_high_voltage_state,
            slots.previous_previous_low_voltage_state,
            slots.previous_previous_high_voltage_state,
        ] {
            ctx.set_initial_state(slot, f64::NAN);
        }
        ctx.set_initial_state(slots.previous_low_current_state, 0.0);
        ctx.set_initial_state(slots.previous_high_current_state, 0.0);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let card = Self::card(ctx)?;
        let wanted = Self::wanted_state(ctx, &card)?;
        let wanted_state = card
            .state(wanted)
            .ok_or_else(|| CmError::Internal(format!("DINPUT state S{wanted} is not modelled")))?;
        let commit = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;

        let level = ctx.input_digital("d").map_or(Level::Unknown, Level::of) as u8 as Value;
        if ctx.is_dc_operating_point() || ctx.time == 0.0 {
            if commit {
                ctx.set_state(Self::NET_AT_ZERO, level);
            }
        } else if commit && ctx.state_prev(Self::NET_AT_ZERO) != level {
            ctx.set_state(Self::RELEASED, 1.0);
        }

        let settled = OutputResistances {
            low: wanted_state.rlo,
            high: wanted_state.rhi,
        };
        let accepted_target = ctx.state_prev(Self::TARGET);
        let resistances = if !ctx.is_transient() || ctx.time == 0.0 || accepted_target < 0.0 {
            if commit {
                ctx.set_state(Self::TARGET, wanted as Value);
                ctx.set_state(Self::START, ctx.time);
                ctx.set_state(Self::FROM_LOW, settled.low);
                ctx.set_state(Self::FROM_HIGH, settled.high);
            }
            settled
        } else {
            let accepted = OutputResistances {
                low: ctx.state_prev(Self::FROM_LOW),
                high: ctx.state_prev(Self::FROM_HIGH),
            };
            let accepted_start = ctx.state_prev(Self::START);
            let heading = card.state(accepted_target as usize).unwrap_or(wanted_state);
            let (from, start) = if accepted_target as usize == wanted {
                (accepted, accepted_start)
            } else {
                // A new state sets off from wherever the drive had got to
                // when the net changed.
                let event = ctx
                    .input_digital_event_time("d")
                    .filter(|time| time.is_finite() && *time <= ctx.time)
                    .unwrap_or(ctx.time);
                (
                    drive_resistances(accepted, heading, accepted_start, event),
                    event,
                )
            };
            if commit {
                ctx.set_state(Self::TARGET, wanted as Value);
                ctx.set_state(Self::START, start);
                ctx.set_state(Self::FROM_LOW, from.low);
                ctx.set_state(Self::FROM_HIGH, from.high);
                let end = start + wanted_state.tsw;
                if wanted_state.tsw > 0.0 && ctx.is_ahead(end) {
                    ctx.request_breakpoint(end);
                }
            }
            drive_resistances(from, wanted_state, start, ctx.time)
        };

        stamp_output_stage(
            ctx,
            "a",
            Self::slots(),
            resistances,
            (card.clo, card.chi),
            Self::rails(ctx),
        );
        Ok(())
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, Complex64)> {
        if !output_port.eq_ignore_ascii_case("a") {
            return Vec::new();
        }
        let Ok(card) = Self::card(ctx) else {
            return Vec::new();
        };
        let Some(state) = card.state(ctx.state_prev(Self::TARGET).max(0.0) as usize) else {
            return Vec::new();
        };
        stage_admittances(
            ctx,
            frequency,
            [("lo", state.rlo, card.clo), ("hi", state.rhi, card.chi)],
        )
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("a")
    }

    /// The drive the bias point settled, and the net's value there, which
    /// `IS=` holds against, are where the transient starts.
    fn starts_from_operating_point(&self) -> bool {
        true
    }

    fn probe_writes_only_outputs(&self) -> bool {
        true
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> crate::xspice::XspiceCheckpointSupport {
        crate::xspice::XspiceCheckpointSupport::Serializable
    }
}

/// The small-signal admittance of a stage whose interface node `a` has a
/// resistor and a capacitor to each rail in `rails`: to `a` itself, and to
/// each rail a node carries.
fn stage_admittances<const N: usize>(
    ctx: &CmContext,
    frequency: Value,
    rails: [(&str, Value, Value); N],
) -> Vec<(String, Complex64)> {
    let omega = 2.0 * std::f64::consts::PI * frequency;
    if !omega.is_finite() {
        return Vec::new();
    }
    let admittance = |resistance: Value, capacitance: Value| {
        Complex64::new(1.0 / resistance, omega * capacitance)
    };
    let mut partials = vec![(
        "a".to_string(),
        rails
            .iter()
            .map(|&(_, resistance, capacitance)| admittance(resistance, capacitance))
            .sum(),
    )];
    for (rail, resistance, capacitance) in rails {
        if ctx.port_node_pair(rail).is_some() {
            partials.push((rail.to_string(), -admittance(resistance, capacitance)));
        }
    }
    partials
}

/// One state of a `DOUTPUT` card.
#[derive(Debug, Clone, Copy)]
struct ReadState {
    level: Level,
    vlo: Value,
    vhi: Value,
}

impl ReadState {
    fn holds(self, voltage: Value) -> bool {
        (self.vlo..=self.vhi).contains(&voltage)
    }

    /// How far `voltage` lies outside this state's range.
    fn distance(self, voltage: Value) -> Value {
        (self.vlo - voltage).max(voltage - self.vhi).max(0.0)
    }
}

/// A `DOUTPUT` card, read once per instance.
#[derive(Debug, Clone, Copy)]
struct ReadCard {
    states: [Option<ReadState>; CARD_STATES],
    rload: Value,
    cload: Value,
    /// The state `SXNAME` names, taken when no range holds the voltage.
    outside: Option<Level>,
}

impl ReadCard {
    fn read(ctx: &CmContext) -> CmResult<Self> {
        let mut states = [None; CARD_STATES];
        for (index, slot) in states.iter_mut().enumerate() {
            let Some(level) = state_level(ctx, index) else {
                continue;
            };
            let vlo = ctx.param_or(&format!("s{index}vlo"), f64::NAN);
            let vhi = ctx.param_or(&format!("s{index}vhi"), f64::NAN);
            if vlo.is_finite() && vhi.is_finite() {
                *slot = Some(ReadState { level, vlo, vhi });
            }
        }
        if states.iter().all(Option::is_none) {
            return Err(CmError::InvalidParameter {
                name: "s0name".to_string(),
                message: "a DOUTPUT card needs at least one state with a name and a voltage \
                          range"
                    .to_string(),
            });
        }
        let rload = ctx.param_or("rload", 1.0e12);
        if !(rload.is_finite() && rload > 0.0) {
            return Err(CmError::InvalidParameter {
                name: "rload".to_string(),
                message: format!("must be a positive resistance, got {rload}"),
            });
        }
        Ok(Self {
            states,
            rload,
            cload: positive_or_zero(ctx, "cload")?,
            outside: ctx
                .string_param("sxname")
                .filter(|name| !name.trim().is_empty())
                .map(Level::named),
        })
    }

    /// The state the voltage puts a device in `present` into: `present`
    /// while its range holds the voltage, else the next whose range does,
    /// searching forward and wrapping. With no range holding it, the
    /// `SXNAME` state, or else the state whose range is nearest.
    fn next(&self, present: Option<usize>, voltage: Value) -> (Option<usize>, Level) {
        if let Some(index) = present
            && let Some(state) = self.states[index]
            && state.holds(voltage)
        {
            return (Some(index), state.level);
        }
        let start = present.map_or(0, |index| index + 1);
        for offset in 0..CARD_STATES {
            let index = (start + offset) % CARD_STATES;
            if let Some(state) = self.states[index]
                && state.holds(voltage)
            {
                return (Some(index), state.level);
            }
        }
        if let Some(level) = self.outside {
            return (None, level);
        }
        let nearest = self
            .states
            .iter()
            .enumerate()
            .filter_map(|(index, state)| state.map(|state| (index, state)))
            .min_by(|(_, a), (_, b)| a.distance(voltage).total_cmp(&b.distance(voltage)))
            .map(|(index, state)| (Some(index), state.level));
        nearest.unwrap_or((None, Level::Unknown))
    }
}

/// PSpice's O device: an analog node, loaded by `RLOAD` and `CLOAD` to its
/// reference node, read onto a digital net through the card's voltage
/// ranges. A state named R or F leaves the net at the level it had: RSpice's
/// digital nets carry no edge ambiguity.
///
/// Ports: `a` the interface node, `ref` the reference node, `d` the digital
/// net the device drives (its `DGTLNET`).
#[derive(Debug, Default)]
pub struct PspiceDOutput;

impl PspiceDOutput {
    /// The card state the device is in, or -1 before the first evaluation
    /// and -2 for a state outside every range.
    const STATE: usize = 0;
    /// The level the device last put on its net, as a [`Level`] index, or
    /// -1 for none yet.
    const DRIVEN: usize = 1;
    const OUTPUT_SLOTS: usize = 0;
    const STATE_COUNT: usize = Self::OUTPUT_SLOTS + 6;

    fn slots() -> DigitalOutputStateSlots {
        DigitalOutputStateSlots {
            previous_low_voltage_state: Self::OUTPUT_SLOTS,
            previous_high_voltage_state: Self::OUTPUT_SLOTS + 1,
            previous_previous_low_voltage_state: Self::OUTPUT_SLOTS + 2,
            previous_previous_high_voltage_state: Self::OUTPUT_SLOTS + 3,
            previous_low_current_state: Self::OUTPUT_SLOTS + 4,
            previous_high_current_state: Self::OUTPUT_SLOTS + 5,
        }
    }

    fn card(ctx: &CmContext) -> CmResult<ReadCard> {
        ctx.prepared(ReadCard::read)
    }
}

impl CodeModel for PspiceDOutput {
    fn name(&self) -> &str {
        "doutput"
    }

    fn description(&self) -> &str {
        "PSpice O device: an analog node read onto a digital net through voltage ranges"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                interface_port("a", "Interface node the device reads"),
                rail_port("ref", "Reference node"),
                PortSpec::output("d", PortType::Digital)
                    .with_description("The digital net the device drives (DGTLNET)"),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            let mut params = vec![
                ParamSpec::real("rload", 1.0e12),
                ParamSpec::real("cload", 0.0),
                ParamSpec::string("sxname", ""),
            ];
            for index in 0..CARD_STATES {
                params.push(ParamSpec::string(format!("s{index}name"), ""));
                for field in ["vlo", "vhi"] {
                    params.push(ParamSpec::real(format!("s{index}{field}"), f64::NAN));
                }
            }
            params
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        Self::card(ctx)?;
        ctx.allocate_states(Self::STATE_COUNT);
        ctx.allocate_int_states(2);
        ctx.set_int_state(Self::STATE, -1);
        ctx.set_int_state(Self::DRIVEN, -1);
        let slots = Self::slots();
        for slot in [
            slots.previous_low_voltage_state,
            slots.previous_high_voltage_state,
            slots.previous_previous_low_voltage_state,
            slots.previous_previous_high_voltage_state,
        ] {
            ctx.set_initial_state(slot, f64::NAN);
        }
        ctx.set_initial_state(slots.previous_low_current_state, 0.0);
        ctx.set_initial_state(slots.previous_high_current_state, 0.0);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let card = Self::card(ctx)?;
        let voltage = ctx.input("a") - ctx.input("ref");
        let present = usize::try_from(ctx.int_state(Self::STATE)).ok();
        let (state, level) = card.next(present, voltage);
        let commit = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
        if commit {
            ctx.set_int_state(Self::STATE, state.map_or(-2, |index| index as i64));
            if let Some(value) = level.value()
                && ctx.int_state(Self::DRIVEN) != level as i64
            {
                ctx.set_output_digital("d", value, 0.0);
                ctx.set_int_state(Self::DRIVEN, level as i64);
            }
        }

        let reference = DigitalRail::Node {
            port: "ref",
            pair: ctx.port_node_pair("ref").unwrap_or((0, 0)),
        };
        stamp_output_stage(
            ctx,
            "a",
            Self::slots(),
            OutputResistances {
                low: card.rload,
                high: Value::INFINITY,
            },
            (card.cload, 0.0),
            DigitalRails {
                low: reference,
                high: reference,
                reference,
            },
        );
        Ok(())
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, Complex64)> {
        if !output_port.eq_ignore_ascii_case("a") {
            return Vec::new();
        }
        let Ok(card) = Self::card(ctx) else {
            return Vec::new();
        };
        stage_admittances(ctx, frequency, [("ref", card.rload, card.cload)])
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("a")
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> crate::xspice::XspiceCheckpointSupport {
        crate::xspice::XspiceCheckpointSupport::Serializable
    }
}
