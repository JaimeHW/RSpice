//! Hosts for the phase detector, sample-and-hold, modulator and varistor.

use super::*;
use crate::device::special_function::{Modulator, PhaseDetector, SampleHold, Varistor};
use std::f64::consts::{PI, TAU};

fn sensed_or_null(terminals: &Terminals<'_>, pin: usize) -> XspicePort {
    if terminals.used(pin) {
        terminals.sensed(pin)
    } else {
        XspicePort::Null
    }
}

/// Where a step's input crossed `level`, as a fraction of the step, when it
/// rose through it.
fn rising_fraction(before: Value, now: Value, level: Value) -> Option<Value> {
    (before < level && now >= level).then(|| ((level - before) / (now - before)).clamp(0.0, 1.0))
}

fn refuse_terminal(element: &Element, device: &str, pin: usize) -> SimulationError {
    SimulationError::Circuit(format!(
        "{}: {device} terminal {pin} must be tied to the common terminal",
        element.name
    ))
}

//=============================================================================
// PHASEDET
//=============================================================================

mod pfd_slot {
    pub(super) const STATE: usize = 0;
    /// The A and B input values; the operating point stores them low.
    pub(super) const A: usize = 1;
    pub(super) const B: usize = 2;
    pub(super) const COUNT: usize = 3;
}

struct PhaseDetectorModel {
    detector: PhaseDetector,
}

impl PhaseDetectorModel {
    fn state(&self, ctx: &CmContext) -> Value {
        if ctx.is_dc_operating_point() || !ctx.is_transient() {
            return 0.0;
        }
        let level = |value: Value| value >= self.detector.reference;
        let before = [
            level(ctx.state_prev(pfd_slot::A)),
            level(ctx.state_prev(pfd_slot::B)),
        ];
        let now = [level(ctx.input("a")), level(ctx.input("b"))];
        PhaseDetector::next(ctx.state_prev(pfd_slot::STATE), before, now)
    }
}

impl CodeModel for PhaseDetectorModel {
    fn name(&self) -> &str {
        "PHASEDET"
    }

    fn description(&self) -> &str {
        "LTspice phase-frequency detector"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::input("a", PortType::DifferentialVoltage).nullable(),
                PortSpec::input("b", PortType::DifferentialVoltage).nullable(),
                PortSpec::input("vout", PortType::DifferentialVoltage),
                PortSpec::output("out", PortType::DifferentialCurrent),
            ]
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
        XspicePeriodicSupport::Unsupported(
            "a phase detector stores which edge came first where its inputs crossed, which \
             only a shooting PSS follows",
        )
    }

    fn event_state(&self, ctx: &CmContext) -> Option<XspiceEventState> {
        // The state is -1, 0 or 1: pumping down, idle or pumping up.
        let state = ctx.state_prev(pfd_slot::STATE);
        Some(XspiceEventState {
            words: vec![("state", (state + 1.0) as u64)],
            reals: Vec::new(),
            busy: false,
        })
    }

    fn restart_event_inputs(&self, ctx: &mut CmContext) {
        ctx.set_initial_state(pfd_slot::A, ctx.input("a"));
        ctx.set_initial_state(pfd_slot::B, ctx.input("b"));
    }

    fn event_thresholds(&self, ctx: &CmContext) -> Vec<XspiceInputThreshold> {
        // Only a rising edge moves the state, and only short of its end:
        // A's toward pumping up, B's toward pumping down.
        let reference = self.detector.reference;
        let state = ctx.state_prev(pfd_slot::STATE);
        [
            ("a", pfd_slot::A, state < 1.0),
            ("b", pfd_slot::B, state > -1.0),
        ]
        .into_iter()
        .filter(|&(_, slot, moves)| moves && ctx.state_prev(slot) < reference)
        .map(|(port, _, _)| XspiceInputThreshold {
            port,
            level: reference,
            rising: Some(true),
        })
        .collect()
    }

    fn event_sources_are_complete(&self) -> bool {
        // The output pumps a current its state picks, which changes where an
        // input crossed: the landing's own instant.
        true
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_states(pfd_slot::COUNT);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let state = self.state(ctx);
        if ctx.is_dc_operating_point() || !ctx.is_transient() {
            // An input already high counts as an edge at the first step.
            ctx.set_initial_state(pfd_slot::STATE, state);
            ctx.set_initial_state(pfd_slot::A, Value::MIN);
            ctx.set_initial_state(pfd_slot::B, Value::MIN);
        } else {
            let (a, b) = (ctx.input("a"), ctx.input("b"));
            ctx.set_state(pfd_slot::STATE, state);
            ctx.set_state(pfd_slot::A, a);
            ctx.set_state(pfd_slot::B, b);
        }
        let (current, _) = self.detector.current(state, ctx.input("vout"));
        ctx.set_output("out", current);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        let (_, conductance) = self
            .detector
            .current(ctx.state(pfd_slot::STATE), ctx.input("vout"));
        vec![("vout".to_string(), conductance)]
    }
}

pub(super) fn phase_detector(
    element: &Element,
    terminals: &Terminals<'_>,
    params: &[(String, Value)],
) -> Result<Hosted, SimulationError> {
    let detector = PhaseDetector::from_params(params).map_err(|e| device_error(element, e))?;
    if !terminals.used(7) {
        return Err(refuse_terminal_output(element, "PHASEDET"));
    }
    Ok(Hosted {
        model: Arc::new(PhaseDetectorModel { detector }),
        ports: vec![
            sensed_or_null(terminals, 1),
            sensed_or_null(terminals, 2),
            terminals.sensed(7),
            terminals.driven(7),
        ],
        capacitances: Vec::new(),
    })
}

fn refuse_terminal_output(element: &Element, device: &str) -> SimulationError {
    SimulationError::Circuit(format!(
        "{}: {device} output terminal 7 is tied to the common terminal",
        element.name
    ))
}

//=============================================================================
// SAMPLEHOLD
//=============================================================================

mod sh_slot {
    /// The value the output holds.
    pub(super) const HELD: usize = 0;
    /// The CLK or S/H input value.
    pub(super) const CONTROL: usize = 1;
    /// The input value.
    pub(super) const INPUT: usize = 2;
    pub(super) const COUNT: usize = 3;
}

struct SampleHoldModel {
    device: SampleHold,
    /// Whether S/H (tracking) rather than CLK (sampling) is connected.
    tracking: bool,
}

impl SampleHoldModel {
    fn control_port(&self) -> &'static str {
        if self.tracking { "sh" } else { "clk" }
    }

    /// The value the output holds, and whether it follows the input now.
    fn held(&self, ctx: &CmContext) -> (Value, bool) {
        let input = ctx.input("in");
        let control = ctx.input(self.control_port());
        let high = control >= self.device.reference;
        if ctx.is_dc_operating_point() || !ctx.is_transient() {
            return (0.0, false);
        }
        let before = ctx.state_prev(sh_slot::CONTROL);
        let input_before = ctx.state_prev(sh_slot::INPUT);
        let at = |fraction: Value| input_before + fraction * (input - input_before);
        if self.tracking {
            if high {
                (input, true)
            } else if before >= self.device.reference {
                // S/H fell within the step: hold the input where it crossed.
                let fraction =
                    ((before - self.device.reference) / (before - control)).clamp(0.0, 1.0);
                (at(fraction), false)
            } else {
                (ctx.state_prev(sh_slot::HELD), false)
            }
        } else {
            match rising_fraction(before, control, self.device.reference) {
                Some(fraction) => (at(fraction), false),
                None => (ctx.state_prev(sh_slot::HELD), false),
            }
        }
    }
}

impl CodeModel for SampleHoldModel {
    fn name(&self) -> &str {
        "SAMPLEHOLD"
    }

    fn description(&self) -> &str {
        "LTspice sample-and-hold"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::input("in", PortType::DifferentialVoltage),
                PortSpec::input("clk", PortType::DifferentialVoltage).nullable(),
                PortSpec::input("sh", PortType::DifferentialVoltage).nullable(),
                PortSpec::input("vout", PortType::DifferentialVoltage),
                PortSpec::output("out", PortType::DifferentialCurrent),
            ]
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
        // Event shooting carries the held value ([`Self::event_state`]);
        // harmonic balance and the shooting of smooth circuits do not.
        XspicePeriodicSupport::Unsupported(
            "a sample-and-hold stores the value its input had where its sample input crossed, \
             which only a shooting PSS follows",
        )
    }

    fn event_state(&self, ctx: &CmContext) -> Option<XspiceEventState> {
        // The held value is a coordinate. Where S/H is high the output follows
        // the input and the value is rewritten every step, which a word
        // tells apart.
        let tracking = self.tracking && ctx.state_prev(sh_slot::CONTROL) >= self.device.reference;
        Some(XspiceEventState {
            words: vec![("tracking", u64::from(tracking))],
            reals: vec![("held", sh_slot::HELD, None)],
            busy: false,
        })
    }

    fn restart_event_inputs(&self, ctx: &mut CmContext) {
        ctx.set_initial_state(sh_slot::CONTROL, ctx.input(self.control_port()));
        ctx.set_initial_state(sh_slot::INPUT, ctx.input("in"));
    }

    fn event_sources(
        &self,
        start: &[Value],
        end: &[Value],
        _times: (Value, Value),
    ) -> Vec<XspiceEventSource> {
        let read = |state: &[Value], slot: usize| state.get(slot).copied().unwrap_or(0.0);
        let reference = self.device.reference;
        let port = self.control_port();
        let (before, control) = (read(start, sh_slot::CONTROL), read(end, sh_slot::CONTROL));
        let (input_before, input) = (read(start, sh_slot::INPUT), read(end, sh_slot::INPUT));
        let holding = XspiceEventSource {
            drives: vec![("out", -1.0 / self.device.rout)],
            slot: sh_slot::HELD,
            carried: 1.0,
            intervals: Vec::new(),
            dated: None,
            inputs: Vec::new(),
        };
        // The value held where the control crossed, a `fraction` of the way
        // through the step, and that fraction's partials in the control at
        // the step's two ends.
        let sampled = |fraction: Value, (at_before, at_control): (Value, Value)| {
            let change = input - input_before;
            XspiceEventSource {
                carried: 0.0,
                inputs: vec![
                    ("in", 1.0 - fraction, fraction),
                    (port, at_before * change, at_control * change),
                ],
                ..holding.clone()
            }
        };
        let source = if self.tracking {
            if control >= reference {
                // The output follows the input, through its partial in it.
                XspiceEventSource {
                    drives: vec![("out", 0.0)],
                    carried: 0.0,
                    inputs: vec![("in", 0.0, 1.0)],
                    ..holding
                }
            } else if before >= reference {
                let span = before - control;
                sampled(
                    ((before - reference) / span).clamp(0.0, 1.0),
                    (
                        (reference - control) / (span * span),
                        (before - reference) / (span * span),
                    ),
                )
            } else {
                holding
            }
        } else {
            match rising_fraction(before, control, reference) {
                Some(fraction) => {
                    let span = control - before;
                    sampled(
                        fraction,
                        (
                            (reference - control) / (span * span),
                            -(reference - before) / (span * span),
                        ),
                    )
                }
                None => holding,
            }
        };
        vec![source]
    }

    fn event_sources_are_complete(&self) -> bool {
        true
    }

    fn event_thresholds(&self, ctx: &CmContext) -> Vec<XspiceInputThreshold> {
        // CLK samples rising; S/H starts following rising and holds falling.
        let reference = self.device.reference;
        let below = ctx.state_prev(sh_slot::CONTROL) < reference;
        if !self.tracking && !below {
            return Vec::new();
        }
        vec![XspiceInputThreshold {
            port: self.control_port(),
            level: reference,
            rising: Some(below),
        }]
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_states(sh_slot::COUNT);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let (held, _) = self.held(ctx);
        let (input, control) = (ctx.input("in"), ctx.input(self.control_port()));
        if ctx.is_dc_operating_point() || !ctx.is_transient() {
            ctx.set_initial_state(sh_slot::HELD, held);
            ctx.set_initial_state(sh_slot::CONTROL, control);
            ctx.set_initial_state(sh_slot::INPUT, input);
        } else {
            ctx.set_state(sh_slot::HELD, held);
            ctx.set_state(sh_slot::CONTROL, control);
            ctx.set_state(sh_slot::INPUT, input);
        }
        let (current, _) = self.device.current(held, ctx.input("vout"));
        ctx.set_output("out", current);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        let (held, follows) = self.held(ctx);
        let (_, conductance) = self.device.current(held, ctx.input("vout"));
        let mut partials = vec![("vout".to_string(), conductance)];
        if follows {
            partials.push(("in".to_string(), -1.0 / self.device.rout));
        }
        partials
    }
}

pub(super) fn sample_hold(
    element: &Element,
    terminals: &Terminals<'_>,
    params: &[(String, Value)],
) -> Result<Hosted, SimulationError> {
    let device = SampleHold::from_params(params).map_err(|e| device_error(element, e))?;
    let tracking = match (terminals.used(3), terminals.used(4)) {
        (true, false) => false,
        (false, true) => true,
        (true, true) => {
            return Err(SimulationError::Circuit(format!(
                "{}: SAMPLEHOLD takes CLK (terminal 3) or S/H (terminal 4), not both",
                element.name
            )));
        }
        (false, false) => {
            return Err(SimulationError::Circuit(format!(
                "{}: SAMPLEHOLD needs CLK (terminal 3) or S/H (terminal 4) connected",
                element.name
            )));
        }
    };
    if terminals.used(6) {
        return Err(refuse_terminal(element, "SAMPLEHOLD", 6));
    }
    if !terminals.used(7) {
        return Err(refuse_terminal_output(element, "SAMPLEHOLD"));
    }
    Ok(Hosted {
        model: Arc::new(SampleHoldModel { device, tracking }),
        ports: vec![
            XspicePort::DifferentialVoltage {
                pos: terminals.node(1).to_string(),
                neg: terminals.node(2).to_string(),
            },
            sensed_or_null(terminals, 3),
            sensed_or_null(terminals, 4),
            terminals.sensed(7),
            terminals.driven(7),
        ],
        capacitances: Vec::new(),
    })
}

//=============================================================================
// MODULATOR
//=============================================================================

mod mod_slot {
    /// The oscillator phase in radians, within one turn.
    pub(super) const PHASE: usize = 0;
    /// The frequency at the accepted point.
    pub(super) const FREQUENCY: usize = 1;
    /// The amplitude at the accepted point.
    pub(super) const AMPLITUDE: usize = 2;
    pub(super) const COUNT: usize = 3;
}

/// Time steps per oscillator period the modulator asks for.
const STEPS_PER_PERIOD: Value = 50.0;

struct ModulatorModel {
    modulator: Modulator,
    /// Whether FM (terminal 1) and AM (terminal 2) are used.
    fm: bool,
    am: bool,
    /// Whether `cos` (terminal 6) and `sin` (terminal 7) are used.
    outputs: [bool; 2],
}

impl ModulatorModel {
    fn frequency(&self, ctx: &CmContext) -> Value {
        let fm = if self.fm { ctx.input("fm") } else { 1.0 };
        let Modulator { mark, space, .. } = self.modulator;
        space + (mark - space) * fm
    }

    fn amplitude(&self, ctx: &CmContext) -> Value {
        if self.am { ctx.input("am") } else { 1.0 }
    }

    /// The phase, and its partial with respect to the FM input.
    fn phase(&self, ctx: &CmContext) -> (Value, Value) {
        if ctx.is_dc_operating_point() || !ctx.is_transient() {
            return (0.0, 0.0);
        }
        let dt = ctx.time - ctx.time_prev;
        let advance = PI * (ctx.state_prev(mod_slot::FREQUENCY) + self.frequency(ctx)) * dt;
        let Modulator { mark, space, .. } = self.modulator;
        (
            (ctx.state_prev(mod_slot::PHASE) + advance).rem_euclid(TAU),
            PI * (mark - space) * dt,
        )
    }

    /// The used outputs as (sense port, drive port, is `sin`).
    fn output_ports(&self) -> impl Iterator<Item = (&'static str, &'static str, bool)> + '_ {
        [("vcos", "cos", false), ("vsin", "sin", true)]
            .into_iter()
            .zip(self.outputs)
            .filter(|(_, used)| *used)
            .map(|(ports, _)| ports)
    }
}

impl CodeModel for ModulatorModel {
    fn name(&self) -> &str {
        "MODULATOR"
    }

    fn description(&self) -> &str {
        "LTspice quadrature modulator"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::input("fm", PortType::DifferentialVoltage).nullable(),
                PortSpec::input("am", PortType::DifferentialVoltage).nullable(),
                PortSpec::input("vcos", PortType::DifferentialVoltage).nullable(),
                PortSpec::output("cos", PortType::DifferentialCurrent).nullable(),
                PortSpec::input("vsin", PortType::DifferentialVoltage).nullable(),
                PortSpec::output("sin", PortType::DifferentialCurrent).nullable(),
            ]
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
        // Event shooting carries the phase ([`Self::event_state`]); harmonic
        // balance and the shooting of smooth circuits do not.
        XspicePeriodicSupport::Unsupported(
            "a modulator integrates its oscillator phase over accepted steps, which only a \
             shooting PSS follows",
        )
    }

    fn event_state(&self, _ctx: &CmContext) -> Option<XspiceEventState> {
        // The phase is an angle within one turn. The frequency and the
        // amplitude are rewritten from the inputs a period starts from.
        Some(XspiceEventState {
            words: Vec::new(),
            reals: vec![("phase", mod_slot::PHASE, Some(TAU))],
            busy: false,
        })
    }

    fn restart_event_inputs(&self, ctx: &mut CmContext) {
        ctx.set_initial_state(mod_slot::FREQUENCY, self.frequency(ctx));
        ctx.set_initial_state(mod_slot::AMPLITUDE, self.amplitude(ctx));
    }

    fn event_sources(
        &self,
        start: &[Value],
        end: &[Value],
        (from_time, to_time): (Value, Value),
    ) -> Vec<XspiceEventSource> {
        let read = |state: &[Value], slot: usize| state.get(slot).copied().unwrap_or(0.0);
        let h = to_time - from_time;
        let (phase, amplitude) = (read(end, mod_slot::PHASE), read(end, mod_slot::AMPLITUDE));
        let rout = self.modulator.rout;
        // I = (V − A·cos φ)/ROUT and (V − A·sin φ)/ROUT move with the phase
        // by A·sin φ/ROUT and −A·cos φ/ROUT.
        let drives = self
            .output_ports()
            .map(|(_, drive, sine)| {
                let slope = if sine { -phase.cos() } else { phase.sin() };
                (drive, amplitude * slope / rout)
            })
            .collect();
        // The step advances the phase by π·(f_start + f_end)·h, and each
        // frequency moves with FM by MARK − SPACE.
        let rate = PI * (read(start, mod_slot::FREQUENCY) + read(end, mod_slot::FREQUENCY));
        let Modulator { mark, space, .. } = self.modulator;
        let fm = PI * (mark - space) * h;
        vec![XspiceEventSource {
            drives,
            slot: mod_slot::PHASE,
            carried: 1.0,
            intervals: vec![(XspiceEventTime::Start, XspiceEventTime::End, rate)],
            dated: None,
            // The outputs move with FM at the step's end through the phase.
            // The operator the recurrence reads at an accepted point holds
            // no such partial: the model reads that point's step as complete,
            // so its phase's partial in FM there is zero. The recurrence
            // couples the path itself.
            inputs: if self.fm {
                vec![("fm", fm, fm)]
            } else {
                Vec::new()
            },
        }]
    }

    fn event_sources_are_complete(&self) -> bool {
        true
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_states(mod_slot::COUNT);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let (phase, _) = self.phase(ctx);
        let frequency = self.frequency(ctx);
        let amplitude = self.amplitude(ctx);
        if ctx.is_dc_operating_point() || !ctx.is_transient() {
            ctx.set_initial_state(mod_slot::PHASE, phase);
            ctx.set_initial_state(mod_slot::FREQUENCY, frequency);
            ctx.set_initial_state(mod_slot::AMPLITUDE, amplitude);
        } else {
            ctx.set_state(mod_slot::PHASE, phase);
            ctx.set_state(mod_slot::FREQUENCY, frequency);
            ctx.set_state(mod_slot::AMPLITUDE, amplitude);
            // The breakpoints pace a free run's steps. A segment from an
            // image keeps the mesh of the run that took them, which they
            // would cut wherever FM moved them.
            if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe
                && frequency != 0.0
                && !ctx.is_segment_from_image()
            {
                ctx.request_breakpoint(ctx.time + 1.0 / (STEPS_PER_PERIOD * frequency.abs()));
            }
        }
        let rout = self.modulator.rout;
        for (sense, drive, sine) in self.output_ports() {
            let source = amplitude * if sine { phase.sin() } else { phase.cos() };
            ctx.set_output(drive, (ctx.input(sense) - source) / rout);
        }
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        let Some((sense, _, sine)) = self
            .output_ports()
            .find(|(_, drive, _)| output_port.eq_ignore_ascii_case(drive))
        else {
            return Vec::new();
        };
        let (phase, d_phase) = self.phase(ctx);
        let amplitude = self.amplitude(ctx);
        let rout = self.modulator.rout;
        // d/dφ of A·sin φ is A·cos φ, and of A·cos φ is −A·sin φ.
        let (wave, slope) = if sine {
            (phase.sin(), phase.cos())
        } else {
            (phase.cos(), -phase.sin())
        };
        let mut partials = vec![(sense.to_string(), 1.0 / rout)];
        if self.am {
            partials.push(("am".to_string(), -wave / rout));
        }
        if self.fm {
            partials.push(("fm".to_string(), -amplitude * slope * d_phase / rout));
        }
        partials
    }
}

pub(super) fn modulator(
    element: &Element,
    terminals: &Terminals<'_>,
    params: &[(String, Value)],
) -> Result<Hosted, SimulationError> {
    let modulator = Modulator::from_params(params).map_err(|e| device_error(element, e))?;
    let outputs = [terminals.used(6), terminals.used(7)];
    let mut ports = vec![sensed_or_null(terminals, 1), sensed_or_null(terminals, 2)];
    for (pin, used) in [(6, outputs[0]), (7, outputs[1])] {
        if used {
            ports.push(terminals.sensed(pin));
            ports.push(terminals.driven(pin));
        } else {
            ports.push(XspicePort::Null);
            ports.push(XspicePort::Null);
        }
    }
    Ok(Hosted {
        model: Arc::new(ModulatorModel {
            modulator,
            fm: terminals.used(1),
            am: terminals.used(2),
            outputs,
        }),
        ports,
        capacitances: Vec::new(),
    })
}

//=============================================================================
// VARISTOR
//=============================================================================

struct VaristorModel {
    varistor: Varistor,
}

impl CodeModel for VaristorModel {
    fn name(&self) -> &str {
        "VARISTOR"
    }

    fn description(&self) -> &str {
        "LTspice voltage-controlled varistor"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::input("ctl", PortType::DifferentialVoltage),
                PortSpec::input("vout", PortType::DifferentialVoltage),
                PortSpec::output("out", PortType::DifferentialCurrent),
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
        let (current, _, _) = self.varistor.current(ctx.input("vout"), ctx.input("ctl"));
        ctx.set_output("out", current);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        let (_, d_out, d_control) = self.varistor.current(ctx.input("vout"), ctx.input("ctl"));
        vec![("vout".to_string(), d_out), ("ctl".to_string(), d_control)]
    }
}

pub(super) fn varistor(
    element: &Element,
    terminals: &Terminals<'_>,
    params: &[(String, Value)],
) -> Result<Hosted, SimulationError> {
    let varistor = Varistor::from_params(params).map_err(|e| device_error(element, e))?;
    if !terminals.used(7) {
        return Err(refuse_terminal_output(element, "VARISTOR"));
    }
    Ok(Hosted {
        model: Arc::new(VaristorModel { varistor }),
        ports: vec![
            XspicePort::DifferentialVoltage {
                pos: terminals.node(1).to_string(),
                neg: terminals.node(2).to_string(),
            },
            terminals.sensed(7),
            terminals.driven(7),
        ],
        capacitances: Vec::new(),
    })
}
