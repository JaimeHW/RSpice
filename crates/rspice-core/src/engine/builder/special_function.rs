//! Elaboration of the special-function devices: LTspice's, and RSpice's own
//! D, JK and T flip-flops.
//!
//! Each instance runs as an analog behavioral model on the code-model host.
//! Inputs are differential voltage ports against the device common. Each
//! output is a current port on (output, common) whose Norton linearization
//! reads its own terminal voltage through a sensing port, so clamps and
//! output impedances stamp as conductances in every analysis. Output
//! capacitance is an ordinary capacitor to the common.

use super::*;
use crate::device::special_function::{
    Gate, GateFunction, Ota, OutputStage, Schmitt, Sequential, SequentialFunction,
    SpecialFunctionError,
};
use crate::expr::{
    CompiledExpr, Expr, compile_shared, function_uses_implicit_time, parse_expression_strict,
};
use crate::netlist::SpecialFunction;
use crate::xspice::{
    CmContext, CmResult, CodeModel, EvaluationPhase, ParamSpec, PortNoiseCurrent, PortSpec,
    PortType, XspiceCheckpointSupport, XspiceEventSource, XspiceEventState, XspiceEventTime,
    XspiceInputThreshold, XspiceInstance, XspicePeriodicSupport, XspiceSmallSignalDescriptor,
};
use std::sync::Arc;

mod mixed;

/// The terminals of one instance, with every terminal tied to the common
/// reported as unused.
struct Terminals<'a> {
    nodes: &'a [String],
}

impl<'a> Terminals<'a> {
    fn new(element: &'a Element) -> Result<Self, SimulationError> {
        if element.nodes.len() != 8 {
            return Err(SimulationError::Circuit(format!(
                "special function {} needs eight terminals, found {}",
                element.name,
                element.nodes.len()
            )));
        }
        Ok(Self {
            nodes: &element.nodes,
        })
    }

    /// Terminal `pin` (1-based).
    fn node(&self, pin: usize) -> &'a str {
        &self.nodes[pin - 1]
    }

    fn common(&self) -> &'a str {
        self.node(8)
    }

    fn used(&self, pin: usize) -> bool {
        !self.node(pin).eq_ignore_ascii_case(self.common())
    }

    /// The voltage port of terminal `pin` against the common.
    fn sensed(&self, pin: usize) -> XspicePort {
        XspicePort::DifferentialVoltage {
            pos: self.node(pin).to_string(),
            neg: self.common().to_string(),
        }
    }

    fn driven(&self, pin: usize) -> XspicePort {
        XspicePort::DifferentialCurrent {
            pos: self.node(pin).to_string(),
            neg: self.common().to_string(),
        }
    }
}

fn device_error(element: &Element, error: SpecialFunctionError) -> SimulationError {
    SimulationError::Circuit(format!("{}: {error}", element.name))
}

/// A device's code model, the ports it connects, and the capacitance it puts
/// from each output terminal to the common.
struct Hosted {
    model: Arc<dyn CodeModel>,
    ports: Vec<XspicePort>,
    capacitances: Vec<(usize, Value)>,
}

/// Build one special-function instance into `circuit`. `params` are its
/// numeric parameters and the noise densities the flattener kept as
/// expressions of frequency and the operating point.
pub(super) fn build(
    circuit: &mut CircuitData,
    element: &Element,
    function: SpecialFunction,
    params: &[(String, Value)],
    densities: &[(String, String)],
    temperature: Value,
) -> Result<(), SimulationError> {
    let terminals = Terminals::new(element)?;
    if function != SpecialFunction::Ota
        && let Some((name, _)) = densities.first()
    {
        return Err(SimulationError::Circuit(format!(
            "{}: parameter {name} must be a constant",
            element.name
        )));
    }
    // The node an OTA's common-mode input current noise is injected into.
    let mut common_mode_node = None;
    let Hosted {
        model,
        ports,
        capacitances,
    } = match function {
        SpecialFunction::Ota => {
            let ota = Ota::from_params(params).map_err(|error| device_error(element, error))?;
            let mut en = None;
            let mut in_ = None;
            let mut incm = None;
            for (name, expression) in densities {
                let slot = match name.to_ascii_uppercase().as_str() {
                    "EN" => &mut en,
                    "IN" => &mut in_,
                    "INCM" => &mut incm,
                    _ => {
                        return Err(SimulationError::Circuit(format!(
                            "{}: parameter {name} must be a constant",
                            element.name
                        )));
                    }
                };
                *slot = Some(noise_density(element, name, expression)?);
            }
            if incm.is_some() || ota.noise.incm > 0.0 {
                common_mode_node = Some(format!("{}#ICM", element.name));
            }
            for pin in [5, 6] {
                if terminals.used(pin) {
                    // LTspice gives these terminals no documented use, and no
                    // run settles what terminal 6 does beyond drawing a fixed
                    // current.
                    return Err(SimulationError::Circuit(format!(
                        "{}: OTA terminal {pin} is connected to node {}; RSpice requires \
                         OTA terminals 5 and 6 on the common node (terminal 8, {})",
                        element.name,
                        terminals.node(pin),
                        terminals.common()
                    )));
                }
            }
            let multiplier = terminals.used(3) || terminals.used(4);
            let ports = vec![
                XspicePort::DifferentialVoltage {
                    pos: terminals.node(2).to_string(),
                    neg: terminals.node(1).to_string(),
                },
                if multiplier {
                    XspicePort::DifferentialVoltage {
                        pos: terminals.node(3).to_string(),
                        neg: terminals.node(4).to_string(),
                    }
                } else {
                    XspicePort::Null
                },
                terminals.sensed(7),
                terminals.driven(7),
                match &common_mode_node {
                    Some(node) => XspicePort::DifferentialCurrent {
                        pos: node.clone(),
                        neg: terminals.common().to_string(),
                    },
                    None => XspicePort::Null,
                },
            ];
            Hosted {
                capacitances: vec![(7, ota.cout)],
                model: Arc::new(OtaModel {
                    ota,
                    multiplier,
                    en,
                    in_,
                    incm,
                    common_mode: common_mode_node.is_some(),
                }),
                ports,
            }
        }
        SpecialFunction::Buf
        | SpecialFunction::And
        | SpecialFunction::Or
        | SpecialFunction::Xor
        | SpecialFunction::Schmitt
        | SpecialFunction::DFlop
        | SpecialFunction::SrFlop
        | SpecialFunction::Counter
        | SpecialFunction::Dff
        | SpecialFunction::Jkff
        | SpecialFunction::Tff => {
            let (model, ports) = logic_device(element, &terminals, function, params)?;
            let cout = model.stage.cout;
            Hosted {
                model: Arc::new(model),
                ports,
                capacitances: vec![(6, cout), (7, cout)],
            }
        }
        SpecialFunction::PhaseDet => mixed::phase_detector(element, &terminals, params)?,
        SpecialFunction::SampleHold => mixed::sample_hold(element, &terminals, params)?,
        SpecialFunction::Modulator => mixed::modulator(element, &terminals, params)?,
        SpecialFunction::Varistor => mixed::varistor(element, &terminals, params)?,
    };

    let connections =
        coerce_xspice_connections(circuit, model.ports(), &ports, &element.name, model.name())?;
    let mut instance =
        XspiceInstance::new(element.name.clone(), model, connections, &[], &[], &[], &[]).map_err(
            |error| xspice_creation_error(format!("Failed to create {}", element.name), error),
        )?;
    instance.set_temperature(temperature);
    assign_xspice_output_branches(circuit, &mut instance, &element.name)?;
    instance.init().map_err(|error| {
        SimulationError::Circuit(format!("Failed to initialize {}: {error}", element.name))
    })?;
    circuit.add_xspice_instance(instance);

    let common = node_id(circuit, terminals.common());
    if let Some(node) = common_mode_node {
        // LTspice's incm is one noise current driven into both inputs from
        // the common. It is injected into a private node held by a quiet
        // 1 ohm resistor, whose voltage drives a 1 S current into each input.
        let node = node_id(circuit, &node);
        circuit.resistors.add_device_series(
            &element.name,
            format!("{}#ICM", element.name),
            node,
            common,
            1.0,
        );
        circuit.resistors.set_last_noisy(false);
        for pin in [1, 2] {
            let input = node_id(circuit, terminals.node(pin));
            circuit.vccs.add(
                format!("{}#ICM{pin}", element.name),
                VoltageControlledNodes {
                    node_pos: common,
                    node_neg: input,
                    ctrl_pos: node,
                    ctrl_neg: common,
                },
                1.0,
            );
        }
    }
    for (pin, capacitance) in capacitances {
        if capacitance > 0.0 && terminals.used(pin) {
            let node = node_id(circuit, terminals.node(pin));
            circuit.capacitors.add_internal(
                format!("{}#cout{pin}", element.name),
                node,
                common,
                capacitance,
            );
        }
    }
    Ok(())
}

/// A noise density written as an expression: compiled, and held to
/// frequency, temperature, node voltages and branch currents, which the
/// noise analysis reads at the operating point.
fn noise_density(
    element: &Element,
    name: &str,
    expression: &str,
) -> Result<CompiledExpr, SimulationError> {
    let fail = |message: String| {
        SimulationError::Circuit(format!(
            "{}: noise density {name} '{expression}' {message}",
            element.name
        ))
    };
    let parsed = parse_expression_strict(expression).map_err(|error| fail(error.to_string()))?;
    if reads_time(&parsed) {
        return Err(fail("reads the time".to_string()));
    }
    // The program keeps its tree, so the noise analysis can compile it.
    Ok(compile_shared(&Arc::new(parsed)))
}

fn reads_time(expression: &Expr) -> bool {
    match expression {
        Expr::Time => true,
        Expr::Unary { operand, .. } => reads_time(operand),
        Expr::Binary { left, right, .. } => reads_time(left) || reads_time(right),
        Expr::Function { func, args } => {
            function_uses_implicit_time(*func) || args.iter().any(reads_time)
        }
        Expr::LookupTable { input, .. } => reads_time(input),
        _ => false,
    }
}

fn node_id(circuit: &mut CircuitData, name: &str) -> crate::NodeId {
    if name == "0" {
        0
    } else {
        circuit.get_or_create_node(name)
    }
}

//=============================================================================
// OTA
//=============================================================================

struct OtaModel {
    ota: Ota,
    multiplier: bool,
    /// Input voltage, normal-mode and common-mode current noise written as
    /// expressions, which replace the constant densities.
    en: Option<CompiledExpr>,
    in_: Option<CompiledExpr>,
    incm: Option<CompiledExpr>,
    /// Whether the `icm` port reaches the common-mode noise node.
    common_mode: bool,
}

impl OtaModel {
    fn multiplier(&self, ctx: &CmContext) -> Value {
        if self.multiplier {
            ctx.input("mult")
        } else {
            1.0
        }
    }

    /// The current into the output terminal and its partials with respect
    /// to the input, multiplier and output-voltage ports.
    fn output(&self, ctx: &CmContext) -> (Value, [Value; 3]) {
        let drive = self.ota.drive(ctx.input("in"), self.multiplier(ctx));
        let v = ctx.input("vout");
        let (clamp, clamp_conductance) = self.ota.clamp(v);
        let load = self.ota.rout.map_or(0.0, |rout| 1.0 / rout);
        (
            clamp + load * v - drive.current,
            [
                -drive.d_input,
                -drive.d_multiplier,
                clamp_conductance + load,
            ],
        )
    }
}

impl CodeModel for OtaModel {
    fn expressions(&self) -> Vec<&CompiledExpr> {
        [&self.en, &self.in_, &self.incm]
            .into_iter()
            .flatten()
            .collect()
    }

    fn name(&self) -> &str {
        "OTA"
    }

    fn description(&self) -> &str {
        "LTspice transconductance amplifier"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::input("in", PortType::DifferentialVoltage),
                PortSpec::input("mult", PortType::DifferentialVoltage).nullable(),
                PortSpec::input("vout", PortType::DifferentialVoltage),
                PortSpec::output("out", PortType::DifferentialCurrent),
                PortSpec::output("icm", PortType::DifferentialCurrent).nullable(),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        &[]
    }

    fn probe_writes_only_outputs(&self) -> bool {
        true
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        Ok(XspiceSmallSignalDescriptor::AffineAc)
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Stateless
    }

    fn periodic_support(&self, _ctx: &CmContext) -> XspicePeriodicSupport {
        XspicePeriodicSupport::Memoryless
    }

    fn partials_are_exact(&self) -> bool {
        true
    }

    fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let (current, _) = self.output(ctx);
        ctx.set_output("out", current);
        if self.common_mode {
            // The port only carries the common-mode noise current.
            ctx.set_output("icm", 0.0);
        }
        Ok(())
    }

    fn port_noise_currents(&self, ctx: &CmContext) -> Vec<PortNoiseCurrent> {
        let noise = &self.ota.noise;
        let drive = self.ota.drive(ctx.input("in"), self.multiplier(ctx));
        // The input voltage noise reaches the output through the
        // transconductance at the bias; the normal-mode current noise flows
        // between the inputs.
        vec![
            PortNoiseCurrent {
                mechanism: "en",
                port: "out",
                white: match self.en {
                    Some(_) => drive.d_input.powi(2),
                    None => (drive.d_input * noise.en).powi(2),
                },
                corner: noise.enk,
                spectrum: self.en.clone(),
            },
            PortNoiseCurrent {
                mechanism: "in",
                port: "in",
                white: match self.in_ {
                    Some(_) => 1.0,
                    None => noise.in_.powi(2),
                },
                corner: noise.ink,
                spectrum: self.in_.clone(),
            },
            PortNoiseCurrent {
                mechanism: "icm",
                port: "icm",
                white: match self.incm {
                    Some(_) => 1.0,
                    None => noise.incm.powi(2),
                },
                corner: noise.incmk,
                spectrum: self.incm.clone(),
            },
        ]
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        let (_, [d_input, d_multiplier, d_output]) = self.output(ctx);
        let mut partials = vec![("in".to_string(), d_input), ("vout".to_string(), d_output)];
        if self.multiplier {
            partials.push(("mult".to_string(), d_multiplier));
        }
        partials
    }
}

//=============================================================================
// Gates, Schmitt triggers, flip-flops and the counter
//=============================================================================

/// What a logic device decides from its inputs.
enum Decision {
    /// A gate over the used inputs among terminals 1 to 5.
    Gate { gate: Gate, used: [bool; 5] },
    /// A Schmitt trigger on `V1 − V2`.
    Schmitt(Schmitt),
    /// A flip-flop or counter over the used inputs among terminals 1 to 5.
    Sequential { device: Sequential, used: [bool; 5] },
}

/// Accepted-state slots of a logic device. An output word holds the level
/// of `Q` in bit 0 and that of `_Q` in bit 1.
mod slot {
    /// The output word the device's inputs call for.
    pub(super) const DESIRED: usize = 0;
    /// When `Q`'s level in that word was called for.
    pub(super) const SINCE: usize = 1;
    /// The output word the outputs are driven toward.
    pub(super) const LEVEL: usize = 2;
    /// The `Q` and `_Q` source positions above the common.
    pub(super) const Q: usize = 3;
    pub(super) const QB: usize = 4;
    /// A flip-flop's Q (and a JKFF's or TFF's latch) or a counter's count.
    pub(super) const STATE: usize = 5;
    /// Each input's value, for edges and threshold crossings.
    pub(super) const INPUTS: usize = 6;
    /// When `Q`'s level it last switched to was called for: its edge is `Td`
    /// after it, and a later level that has not reached its own edge leaves
    /// it as it was.
    pub(super) const SWITCHED: usize = INPUTS + 5;
    /// `_Q`'s own [`SINCE`] and [`SWITCHED`].
    pub(super) const SINCE_QB: usize = SWITCHED + 1;
    pub(super) const SWITCHED_QB: usize = SWITCHED + 2;
    pub(super) const COUNT: usize = SWITCHED + 3;
}

const INPUT_PORTS: [&str; 5] = ["in1", "in2", "in3", "in4", "in5"];

fn word(q: bool, qb: bool) -> Value {
    Value::from(u8::from(q) | (u8::from(qb) << 1))
}

/// The levels of `Q` and `_Q` in an output word.
fn bits(word: Value) -> (bool, bool) {
    (word % 2.0 >= 1.0, word >= 2.0)
}

/// One output of a logic device: its ports and the slots its source and its
/// timing live in. Each output switches `Td` after its own level was called
/// for, so `Q` and `_Q` time their edges apart when they change apart, as a
/// D flip-flop's do as its preset and clear overlap.
#[derive(Clone, Copy)]
struct Output {
    sense: &'static str,
    drive: &'static str,
    /// Whether this is `Q` (terminal 7) rather than `_Q` (terminal 6).
    q: bool,
    source: usize,
    since: usize,
    switched: usize,
}

impl Output {
    /// This output's level in an output word.
    fn bit(self, word: Value) -> bool {
        let (q, qb) = bits(word);
        if self.q { q } else { qb }
    }
}

/// `_Q` and `Q`, in terminal order.
const OUTPUTS: [Output; 2] = [
    Output {
        sense: "vqb",
        drive: "qb",
        q: false,
        source: slot::QB,
        since: slot::SINCE_QB,
        switched: slot::SWITCHED_QB,
    },
    Output {
        sense: "vq",
        drive: "q",
        q: true,
        source: slot::Q,
        since: slot::SINCE,
        switched: slot::SWITCHED,
    },
];

struct LogicModel {
    name: &'static str,
    decision: Decision,
    stage: OutputStage,
    /// Whether `_Q` (terminal 6) and `Q` (terminal 7) are used.
    outputs: [bool; 2],
}

impl LogicModel {
    /// The value input `index` reads against its threshold: a DFF's, JKFF's
    /// or TFF's PRE and CLR as `Pclevel` reads them, any other input as its
    /// voltage.
    fn read_input(&self, ctx: &CmContext, index: usize) -> Value {
        let voltage = ctx.input(INPUT_PORTS[index]);
        match &self.decision {
            Decision::Sequential { device, .. } if self.reads_preset_clear(index) => {
                device.preset_clear(voltage)
            }
            _ => voltage,
        }
    }

    /// Whether a source at `x` is past the middle of its swing toward high.
    fn past_middle(&self, x: Value) -> bool {
        let stage = &self.stage;
        (x - 0.5 * (stage.vhigh + stage.vlow)) * (stage.vhigh - stage.vlow) >= 0.0
    }

    /// Whether a JKFF's or TFF's latch reads high a source at `x` moving
    /// toward the `high` level: once it is past the middle of its swing, or
    /// within roundoff of it, as it is at the breakpoint there.
    fn reads_high(&self, x: Value, high: bool) -> bool {
        match self.middle_left(x, high) {
            Some(left) if left > RAMP_RESOLUTION * self.stage.trise.max(self.stage.tfall) => !high,
            Some(_) => high,
            None => self.past_middle(x),
        }
    }

    /// How long a source at `x` moving toward the `high` level takes to cross
    /// the middle of its swing; None once it has, and for a source that
    /// jumps.
    fn middle_left(&self, x: Value, high: bool) -> Option<Value> {
        if self.past_middle(x) == high {
            return None;
        }
        let stage = &self.stage;
        let middle = 0.5 * (stage.vhigh + stage.vlow);
        Some(stage.ramp_duration(x, high)? - stage.ramp_duration(middle, high)?)
    }

    /// [`Self::middle_left`] where a JKFF's or TFF's latch reads the source
    /// change: where it is more than roundoff away.
    fn to_middle(&self, x: Value, high: bool) -> Option<Value> {
        let resolution = RAMP_RESOLUTION * self.stage.trise.max(self.stage.tfall);
        self.middle_left(x, high).filter(|left| *left > resolution)
    }

    /// Whether input `index` is a DFF's, JKFF's or TFF's PRE or CLR.
    fn reads_preset_clear(&self, index: usize) -> bool {
        matches!(
            &self.decision,
            Decision::Sequential { device, .. }
                if index >= 3 && matches!(device.function, SequentialFunction::Clocked(_))
        )
    }

    /// The logic level of each used input among `inputs`, as a sequential
    /// device reads them; `None` for an unused one.
    fn levels(device: &Sequential, used: [bool; 5], inputs: &[Value; 5]) -> [Option<bool>; 5] {
        let mut levels = [None; 5];
        for index in (0..5).filter(|&index| used[index]) {
            levels[index] = Some(inputs[index] >= device.reference);
        }
        levels
    }

    /// The input values, the output word and the sequential state, given the
    /// accepted word and state. A flip-flop or counter keeps its initial
    /// state through the operating point, and there a DFF's, JKFF's or
    /// TFF's outputs show that state whatever PRE and CLR say.
    fn decide(
        &self,
        ctx: &CmContext,
        desired: Value,
        state: Value,
        operating_point: bool,
    ) -> ([Value; 5], Value, Value) {
        let mut inputs = [0.0; 5];
        match &self.decision {
            Decision::Gate { gate, used } => {
                let mut levels = Vec::with_capacity(5);
                for (index, port) in INPUT_PORTS.iter().enumerate() {
                    if used[index] {
                        inputs[index] = ctx.input(port);
                        levels.push(inputs[index] >= gate.reference);
                    }
                }
                let high = gate.function.evaluate(levels);
                (inputs, word(high, !high), 0.0)
            }
            Decision::Schmitt(schmitt) => {
                inputs[0] = ctx.input("in1");
                let high = schmitt.next(bits(desired).0, inputs[0]);
                (inputs, word(high, !high), 0.0)
            }
            Decision::Sequential { device, used } => {
                let mut previous = [0.0; 5];
                for index in (0..5).filter(|&index| used[index]) {
                    inputs[index] = self.read_input(ctx, index);
                    previous[index] = ctx.state_prev(slot::INPUTS + index);
                }
                let now = Self::levels(device, *used, &inputs);
                let (state, both) = if operating_point {
                    (device.initial_state(), false)
                } else {
                    let before = Self::levels(device, *used, &previous);
                    (
                        device.next(state as u32, before, now),
                        device.both_active(now),
                    )
                };
                let (q, qb) = device.outputs(state);
                (inputs, word(q || both, qb || both), Value::from(state))
            }
        }
    }

    /// The input values the first time step reads as the operating point's.
    /// A counter's clock reads low there, so a clock already high counts.
    fn operating_point_inputs(&self, mut inputs: [Value; 5]) -> [Value; 5] {
        if let Decision::Sequential { device, used } = &self.decision
            && matches!(device.function, SequentialFunction::Counter { .. })
            && used[0]
        {
            inputs[0] = Value::MIN;
        }
        inputs
    }

    /// The level each input crosses to change the output word from `desired`.
    fn thresholds(&self, desired: Value) -> [Value; 5] {
        match &self.decision {
            Decision::Gate { gate, .. } => [gate.reference; 5],
            Decision::Schmitt(schmitt) => [schmitt.trip(bits(desired).0); 5],
            Decision::Sequential { device, .. } => [device.reference; 5],
        }
    }

    /// When the output word left `desired` within the step ending at
    /// `ctx.time`: the latest crossing among the inputs that changed side.
    fn crossing(&self, ctx: &CmContext, inputs: &[Value; 5], desired: Value) -> Value {
        let (start, end) = (ctx.time_prev, ctx.time);
        let mut latest = start;
        let thresholds = self.thresholds(desired);
        for (index, input) in inputs.iter().enumerate() {
            let before = ctx.state_prev(slot::INPUTS + index) - thresholds[index];
            let now = input - thresholds[index];
            if (before >= 0.0) != (now >= 0.0) && before != now {
                let fraction = (before / (before - now)).clamp(0.0, 1.0);
                latest = latest.max(start + fraction * (end - start));
            }
        }
        latest
    }

    /// The used outputs.
    fn output_ports(&self) -> impl Iterator<Item = Output> + '_ {
        OUTPUTS
            .into_iter()
            .zip(self.outputs)
            .filter(|(_, used)| *used)
            .map(|(output, _)| output)
    }

    /// Whether the source at `x`, moving toward the `high` level, is still on
    /// its linear ramp. The ramp's end is a breakpoint, and the source landed
    /// there sits within roundoff of it: that much of a ramp is over.
    fn ramping(&self, x: Value, high: bool) -> bool {
        let stage = &self.stage;
        let longest = stage.trise.max(stage.tfall);
        stage
            .ramp_duration(x, high)
            .is_some_and(|ramp| ramp > RAMP_RESOLUTION * longest)
    }

    /// The inputs this device reads, by index among terminals 1 to 5.
    fn used_inputs(&self) -> [bool; 5] {
        match &self.decision {
            Decision::Gate { used, .. } | Decision::Sequential { used, .. } => *used,
            Decision::Schmitt(_) => [true, false, false, false, false],
        }
    }
}

/// The share of an output's rise or fall time below which a ramp left at a
/// breakpoint is roundoff, not a ramp in flight.
const RAMP_RESOLUTION: Value = 1.0e-9;

impl CodeModel for LogicModel {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "LTspice behavioral logic"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            let mut ports: Vec<PortSpec> = INPUT_PORTS
                .iter()
                .map(|name| PortSpec::input(*name, PortType::DifferentialVoltage).nullable())
                .collect();
            for output in OUTPUTS {
                ports.push(PortSpec::input(output.sense, PortType::DifferentialVoltage).nullable());
                ports
                    .push(PortSpec::output(output.drive, PortType::DifferentialCurrent).nullable());
            }
            ports
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        &[]
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        Ok(XspiceSmallSignalDescriptor::AffineAc)
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn periodic_support(&self, _ctx: &CmContext) -> XspicePeriodicSupport {
        // Event shooting carries the state ([`Self::event_state`]); harmonic
        // balance and the shooting of smooth circuits do not.
        XspicePeriodicSupport::Unsupported(match self.decision {
            Decision::Gate { .. } => {
                "a gate's output edge starts its delay where its input crossed and moves at its \
                 rise and fall times, which only a shooting PSS follows"
            }
            Decision::Schmitt(_) => {
                "a Schmitt trigger holds its state between its trip points and times its output \
                 edge from where it tripped, which only a shooting PSS follows"
            }
            Decision::Sequential { .. } => {
                "a flip-flop or counter stores the state its clock edges set, which only a \
                 shooting PSS follows"
            }
        })
    }

    fn event_state(&self, ctx: &CmContext) -> Option<XspiceEventState> {
        // The words are exact small integers: an output word is 0 to 3, a
        // count below the counter's cycles.
        let desired = ctx.state_prev(slot::DESIRED);
        let level = ctx.state_prev(slot::LEVEL);
        let mut words = vec![("desired output", desired as u64), ("output", level as u64)];
        if matches!(self.decision, Decision::Sequential { .. }) {
            words.push(("state", ctx.state_prev(slot::STATE) as u64));
        }
        let mut reals = Vec::new();
        let mut busy = desired != level;
        let slews = self.stage.trise > 0.0 || self.stage.tfall > 0.0;
        for output in self.output_ports() {
            let (name, ramp) = if output.q {
                ("Q", "Q ramping")
            } else {
                ("_Q", "_Q ramping")
            };
            let ramping = self.ramping(ctx.state_prev(output.source), output.bit(level));
            busy |= ramping;
            words.push((ramp, u64::from(ramping)));
            if slews {
                reals.push((name, output.source, None));
            }
        }
        Some(XspiceEventState { words, reals, busy })
    }

    fn restart_event_inputs(&self, ctx: &mut CmContext) {
        for index in 0..5 {
            if self.used_inputs()[index] {
                let value = self.read_input(ctx, index);
                ctx.set_initial_state(slot::INPUTS + index, value);
            }
        }
    }

    fn event_thresholds(&self, ctx: &CmContext) -> Vec<XspiceInputThreshold> {
        let desired = ctx.state_prev(slot::DESIRED);
        let accepted = |index: usize| ctx.state_prev(slot::INPUTS + index);
        // Each used input whose crossing alone would change the decision, with
        // the way it crosses from the accepted side. A PRE or CLR read
        // reflected (`Pclevel` below 0.5) crosses its voltage the other way,
        // and one read at no level (0.5) changes nothing.
        let mut thresholds = Vec::new();
        let mut push = |index: usize, level: Value| {
            let mut rising = accepted(index) < level;
            if let Decision::Sequential { device, .. } = &self.decision
                && self.reads_preset_clear(index)
            {
                if device.preset_clear_level == 0.5 {
                    return;
                }
                rising ^= device.preset_clear_level < 0.5;
            }
            thresholds.push(XspiceInputThreshold {
                port: INPUT_PORTS[index],
                level,
                rising: Some(rising),
            });
        };
        match &self.decision {
            Decision::Schmitt(schmitt) => {
                let high = bits(desired).0;
                thresholds.push(XspiceInputThreshold {
                    port: INPUT_PORTS[0],
                    level: schmitt.trip(high),
                    rising: Some(!high),
                });
            }
            Decision::Gate { gate, used } => {
                let levels = |flipped: Option<usize>| {
                    (0..5).filter(|&index| used[index]).map(move |index| {
                        (accepted(index) >= gate.reference) != (flipped == Some(index))
                    })
                };
                let now = gate.function.evaluate(levels(None));
                for index in (0..5).filter(|&index| used[index]) {
                    if gate.function.evaluate(levels(Some(index))) != now {
                        push(index, gate.reference);
                    }
                }
            }
            Decision::Sequential { device, used } => {
                let state = ctx.state_prev(slot::STATE) as u32;
                let levels = |flipped: Option<usize>| {
                    let mut levels = [None; 5];
                    for index in (0..5).filter(|&index| used[index]) {
                        levels[index] =
                            Some((accepted(index) >= device.reference) != (flipped == Some(index)));
                    }
                    levels
                };
                let before = levels(None);
                // A JKFF's or TFF's latch moves with the clock's fall too.
                let (high, high_b) = bits(ctx.state_prev(slot::LEVEL));
                let (q_past, qb_past) = (
                    self.reads_high(ctx.state_prev(slot::Q), high),
                    self.reads_high(ctx.state_prev(slot::QB), high_b),
                );
                for index in (0..5).filter(|&index| used[index]) {
                    let now = levels(Some(index));
                    let next = device.latch(device.next(state, before, now), now, q_past, qb_past);
                    let (q, qb) = device.outputs(next);
                    let both = device.both_active(now);
                    // The reference reads as itself through `Pclevel`, so a
                    // PRE or CLR crosses its voltage there too.
                    if next != state || word(q || both, qb || both) != desired {
                        push(index, device.reference);
                    }
                }
            }
        }
        thresholds
    }

    fn event_sources(
        &self,
        start: &[Value],
        end: &[Value],
        (from_time, to_time): (Value, Value),
    ) -> Vec<XspiceEventSource> {
        let stage = &self.stage;
        let read = |state: &[Value], slot: usize| state.get(slot).copied().unwrap_or(0.0);
        let (was_level, level) = (read(start, slot::LEVEL), read(end, slot::LEVEL));
        self.output_ports()
            .map(|output| {
                // The output switched inside the step where its level changed,
                // at its edge: the delay after the instant its change was
                // dated from.
                let (from, to) = (output.bit(was_level), output.bit(level));
                let switched = from != to;
                let since = read(end, output.switched);
                let edge = since + stage.delay;
                let x = read(start, output.source);
                let (carried, intervals) = if switched {
                    let (moved, at_moved, before) = stage.slew_partials(x, from, edge - from_time);
                    let (_, carried, after) = stage.slew_partials(moved, to, to_time - edge);
                    (
                        carried * at_moved,
                        vec![
                            (
                                XspiceEventTime::Start,
                                XspiceEventTime::Edge,
                                carried * before,
                            ),
                            (XspiceEventTime::Edge, XspiceEventTime::End, after),
                        ],
                    )
                } else {
                    let (_, carried, rate) = stage.slew_partials(x, to, to_time - from_time);
                    (
                        carried,
                        vec![(XspiceEventTime::Start, XspiceEventTime::End, rate)],
                    )
                };
                XspiceEventSource {
                    drives: vec![(output.drive, stage.source_conductance(to))],
                    slot: output.source,
                    carried,
                    intervals,
                    dated: switched.then_some(since),
                    inputs: Vec::new(),
                }
            })
            .collect()
    }

    fn event_moves(&self, state: &[Value], time: Value) -> Option<Value> {
        let stage = &self.stage;
        let read = |slot: usize| state.get(slot).copied().unwrap_or(0.0);
        let tripdt = stage.tripdt.unwrap_or(0.0);
        let longest = stage.delay.max(stage.trise).max(stage.tfall).max(tripdt);
        let resolution = (RAMP_RESOLUTION * longest).max(64.0 * Value::EPSILON * time.abs());
        let near = |at: Value| (time - at).abs() <= resolution;
        // Each output's edge, where it changes `Td` after its inputs crossed,
        // and the breakpoint `Tripdt` after the edge it last left from, which
        // a later level still short of its own edge does not move.
        if stage.delay > 0.0
            && let Some(output) = OUTPUTS
                .into_iter()
                .find(|output| near(read(output.since) + stage.delay))
        {
            return Some(read(output.since));
        }
        if stage.tripdt.is_some()
            && let Some(output) = OUTPUTS
                .into_iter()
                .find(|output| near(read(output.switched) + stage.delay + tripdt))
        {
            return Some(read(output.switched));
        }
        // A ramp's end, a full ramp after an edge that left the other level,
        // and an edge a source with no ramp jumps from.
        let level = read(slot::LEVEL);
        for output in self.output_ports() {
            let (source, high) = (read(output.source), output.bit(level));
            let switched = read(output.switched);
            let left = switched + stage.delay;
            let Some(full) = stage.ramp_duration(stage.level(!high), high) else {
                if source != stage.level(high) && near(left) {
                    return Some(switched);
                }
                continue;
            };
            let ended = stage
                .ramp_duration(source, high)
                .is_none_or(|ramp| ramp <= RAMP_RESOLUTION * longest);
            if ended && near(left + full) {
                return Some(switched);
            }
        }
        // Where an output that left its rail crosses the middle of its swing
        // while a JKFF's or TFF's latch follows it.
        if let Decision::Sequential { device, used } = &self.decision {
            let inputs: [Value; 5] = std::array::from_fn(|index| read(slot::INPUTS + index));
            if device.latch_follows(Self::levels(device, *used, &inputs)) {
                for output in OUTPUTS {
                    let high = output.bit(level);
                    let switched = read(output.switched);
                    if let Some(middle) = self.to_middle(stage.level(!high), high)
                        && near(switched + stage.delay + middle)
                    {
                        return Some(switched);
                    }
                }
            }
        }
        None
    }

    fn event_sources_are_complete(&self) -> bool {
        true
    }

    fn asked_level(&self, ctx: &CmContext) -> Option<Value> {
        match self.decision {
            Decision::Gate { .. } | Decision::Schmitt(_) if self.stage.initial.is_none() => {
                Some(ctx.state(slot::DESIRED))
            }
            _ => None,
        }
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_states(slot::COUNT);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        // Every evaluation rewrites the candidate state from the accepted one,
        // so a probe may write it too: the output partials read it.
        let stage = &self.stage;
        let (level, q, qb) = if ctx.is_dc_operating_point() || !ctx.is_transient() {
            let (inputs, desired, state) = self.decide(
                ctx,
                (ctx.held_level()).unwrap_or_else(|| ctx.state_prev(slot::DESIRED)),
                ctx.state_prev(slot::STATE),
                true,
            );
            // A gate or Schmitt trigger given `IC` drives it here, and its
            // function takes over `Td` after time zero. So does one held at a
            // level its inputs do not ask for.
            let held = match (&self.decision, stage.initial) {
                (Decision::Sequential { .. }, _) => None,
                (_, Some(high)) => Some(word(high, !high)),
                (_, None) => ctx.held_level().filter(|&level| level != desired),
            };
            let level = held.unwrap_or(desired);
            let (high, high_b) = bits(level);
            let (q, qb) = (stage.level(high), stage.level(high_b));
            ctx.set_initial_state(slot::DESIRED, desired);
            ctx.set_initial_state(slot::LEVEL, level);
            ctx.set_initial_state(slot::Q, q);
            ctx.set_initial_state(slot::QB, qb);
            ctx.set_initial_state(slot::STATE, state);
            let since = if held.is_some() { 0.0 } else { Value::MIN };
            for output in OUTPUTS {
                ctx.set_initial_state(output.since, since);
                ctx.set_initial_state(output.switched, since);
            }
            for (index, input) in self.operating_point_inputs(inputs).into_iter().enumerate() {
                ctx.set_initial_state(slot::INPUTS + index, input);
            }
            (level, q, qb)
        } else {
            let (start, now) = (ctx.time_prev, ctx.time);
            let was_desired = ctx.state_prev(slot::DESIRED);
            let was_level = ctx.state_prev(slot::LEVEL);
            let (inputs, desired, mut state) =
                self.decide(ctx, was_desired, ctx.state_prev(slot::STATE), false);
            // When the inputs called for a new word, if they did; each output
            // whose level in it changed takes its edge `Td` after then.
            let crossed =
                (desired != was_desired).then(|| self.crossing(ctx, &inputs, was_desired));
            let mut highs = [false; 2];
            let mut sources = [0.0; 2];
            let mut pending = [None; 2];
            let mut trips = [None; 2];
            for (index, output) in OUTPUTS.into_iter().enumerate() {
                let (wanted, held) = (output.bit(desired), output.bit(was_level));
                let since = match crossed {
                    Some(at) if wanted != output.bit(was_desired) => at,
                    _ => ctx.state_prev(output.since),
                };
                let edge = since + stage.delay;
                let switches = wanted != held && edge <= now;
                let high = if switches { wanted } else { held };
                let x = ctx.state_prev(output.source);
                let x = if switches {
                    stage.slew(stage.slew(x, held, edge - start), wanted, now - edge)
                } else {
                    stage.slew(x, held, now - start)
                };
                let switched = if switches {
                    since
                } else {
                    ctx.state_prev(output.switched)
                };
                ctx.set_state(output.since, since);
                ctx.set_state(output.switched, switched);
                ctx.set_state(output.source, x);
                highs[index] = high;
                sources[index] = x;
                pending[index] = (wanted != high).then_some(edge);
                trips[index] = stage
                    .tripdt
                    .filter(|_| switches)
                    .map(|tripdt| edge + tripdt);
            }
            let ([high_b, high], [qb, q]) = (highs, sources);
            let level = word(high, high_b);
            // A JKFF's or TFF's latch reads the outputs this step ends at.
            let mut follows = false;
            if let Decision::Sequential { device, used } = &self.decision
                && device.has_latch()
            {
                let now_levels = Self::levels(device, *used, &inputs);
                state = Value::from(device.latch(
                    state as u32,
                    now_levels,
                    self.reads_high(q, high),
                    self.reads_high(qb, high_b),
                ));
                follows = device.latch_follows(now_levels);
            }
            ctx.set_state(slot::DESIRED, desired);
            ctx.set_state(slot::LEVEL, level);
            ctx.set_state(slot::STATE, state);
            for (index, input) in inputs.into_iter().enumerate() {
                ctx.set_state(slot::INPUTS + index, input);
            }
            if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
                let ramps = [(q, high), (qb, high_b)].map(|(x, high)| {
                    stage
                        .ramp_duration(x, high)
                        .filter(|ramp| *ramp > 0.0)
                        .map(|ramp| now + ramp)
                });
                // Where an output crosses the middle of its swing while a
                // latch follows it, so the latch moves where it crosses.
                let middles = [(q, high), (qb, high_b)].map(|(x, high)| {
                    follows
                        .then(|| self.to_middle(x, high))
                        .flatten()
                        .map(|left| now + left)
                });
                let times = pending.into_iter().chain(trips).chain(ramps).chain(middles);
                for time in times.flatten() {
                    ctx.request_breakpoint(time);
                }
            }
            (level, q, qb)
        };
        let (high, high_b) = bits(level);
        for output in self.output_ports() {
            let (high, source) = if output.q { (high, q) } else { (high_b, qb) };
            let (current, _) = stage.output_current(high, source, ctx.input(output.sense));
            ctx.set_output(output.drive, current);
        }
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        let level = ctx.state(slot::LEVEL);
        self.output_ports()
            .find(|output| output_port.eq_ignore_ascii_case(output.drive))
            .map(|output| {
                let (_, slope) =
                    self.stage
                        .output_current(output.bit(level), 0.0, ctx.input(output.sense));
                vec![(output.sense.to_string(), slope)]
            })
            .unwrap_or_default()
    }
}

/// The terminals among 1 to 5 a sequential device reads; it ignores the
/// others.
fn sequential_inputs(function: SpecialFunction) -> &'static [usize] {
    match function {
        SpecialFunction::DFlop | SpecialFunction::Dff | SpecialFunction::Tff => &[1, 3, 4, 5],
        SpecialFunction::Jkff => &[1, 2, 3, 4, 5],
        _ => &[1, 2],
    }
}

fn logic_device(
    element: &Element,
    terminals: &Terminals<'_>,
    function: SpecialFunction,
    params: &[(String, Value)],
) -> Result<(LogicModel, Vec<XspicePort>), SimulationError> {
    let name = function.model_token();
    let error = |error| device_error(element, error);
    let gate_function = match function {
        SpecialFunction::Buf | SpecialFunction::Or => Some(GateFunction::Or),
        SpecialFunction::And => Some(GateFunction::And),
        SpecialFunction::Xor => Some(GateFunction::Xor),
        _ => None,
    };
    let (decision, stage) = if let Some(gate_function) = gate_function {
        let gate = Gate::from_params(name, gate_function, params).map_err(error)?;
        let used = [1, 2, 3, 4, 5].map(|pin| terminals.used(pin));
        if !used.contains(&true) {
            return Err(SimulationError::Circuit(format!(
                "{}: {name} has no input; every input terminal is tied to the common",
                element.name
            )));
        }
        let stage = gate.stage;
        (Decision::Gate { gate, used }, stage)
    } else if function == SpecialFunction::Schmitt {
        let schmitt = Schmitt::from_params(params).map_err(error)?;
        for pin in [3, 4, 5] {
            if terminals.used(pin) {
                return Err(SimulationError::Circuit(format!(
                    "{}: SCHMITT terminal {pin} must be tied to the common terminal",
                    element.name
                )));
            }
        }
        let stage = schmitt.stage;
        (Decision::Schmitt(schmitt), stage)
    } else {
        let device = Sequential::from_params(name, params).map_err(error)?;
        let read = sequential_inputs(function);
        let used = [1, 2, 3, 4, 5].map(|pin| read.contains(&pin) && terminals.used(pin));
        let stage = device.stage;
        (Decision::Sequential { device, used }, stage)
    };
    let outputs = [terminals.used(6), terminals.used(7)];
    let mut ports = Vec::with_capacity(9);
    match &decision {
        Decision::Gate { used, .. } | Decision::Sequential { used, .. } => {
            for (index, used) in used.iter().enumerate() {
                ports.push(if *used {
                    terminals.sensed(index + 1)
                } else {
                    XspicePort::Null
                });
            }
        }
        Decision::Schmitt(_) => {
            ports.push(XspicePort::DifferentialVoltage {
                pos: terminals.node(1).to_string(),
                neg: terminals.node(2).to_string(),
            });
            ports.extend(std::iter::repeat_n(XspicePort::Null, 4));
        }
    }
    for (pin, used) in [(6, outputs[0]), (7, outputs[1])] {
        if used {
            ports.push(terminals.sensed(pin));
            ports.push(terminals.driven(pin));
        } else {
            ports.push(XspicePort::Null);
            ports.push(XspicePort::Null);
        }
    }
    Ok((
        LogicModel {
            name,
            decision,
            stage,
            outputs,
        },
        ports,
    ))
}
