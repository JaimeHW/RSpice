//! Elaboration of an electronic load.
//!
//! The load runs as a compiled code model on the code-model host. It reads
//! the voltage across its terminals and its setpoint, which is the voltage of
//! the private source that carries the card's value, waveform and AC
//! magnitude, and drives its sink current between its terminals. Its partials
//! stamp it as a conductance and a transconductance to the setpoint in every
//! analysis. A zero-volt meter in series with its positive terminal carries
//! that current under the load's own name (see `lead_current_meters`), so
//! `I(I1)` and `P(I1)` read it.

use super::*;
use crate::Complex64;
use crate::device::electronic_load::{CurrentKnee, LoadLaw, LoadMode, Sink};
use crate::netlist::ElectronicLoadMode;
use crate::xspice::{
    CmContext, CmResult, CodeModel, ParamSpec, PortSpec, PortType, XspiceCheckpointSupport,
    XspiceInstance, XspicePeriodicSupport, XspiceSmallSignalDescriptor,
};
use std::sync::{Arc, OnceLock};

/// The knee a load bends at when its card gives none: LTspice's `load`
/// and the resistive and voltage modes at 0.5 V, and both tools' `P=` at
/// 1 V.
fn default_knee(mode: ElectronicLoadMode) -> Value {
    match mode {
        ElectronicLoadMode::ConstantPower => 1.0,
        _ => 0.5,
    }
}

/// LTspice's idealized diode's default on-resistance, the slope a
/// constant-voltage load regulates with.
const DEFAULT_SLOPE: Value = 1e-3;

/// The load's law and whether it latches on, read from its parameters.
pub(super) fn law(
    element: &Element,
    mode: ElectronicLoadMode,
    params: &[(String, Value)],
) -> Result<(LoadLaw, bool), SimulationError> {
    let param = |key: &str| {
        params
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| *value)
    };
    let positive = |key: &str, quantity: &str| -> Result<Option<Value>, SimulationError> {
        match param(key) {
            Some(value) if value.is_nan() || value <= 0.0 => {
                Err(SimulationError::Circuit(format!(
                    "{}: the {quantity} must be more than zero, found {value}",
                    element.name
                )))
            }
            value => Ok(value),
        }
    };
    let knee = positive("VKNEE", "knee voltage")?.unwrap_or_else(|| default_knee(mode));
    let slope = positive("RSLOPE", "slope resistance")?.unwrap_or(DEFAULT_SLOPE);
    let current_limit = positive("ILIMIT", "current limit")?;
    let turn_on = param("VON");
    let latch = match param("LATCH") {
        None | Some(1.0) => true,
        Some(0.0) => false,
        Some(value) => {
            return Err(SimulationError::Circuit(format!(
                "{}: LATCH= takes 1 or 0, found {value}",
                element.name
            )));
        }
    };
    let (mode, current_knee) = match mode {
        ElectronicLoadMode::ConstantCurrent => (LoadMode::ConstantCurrent, CurrentKnee::Load),
        ElectronicLoadMode::SaturatingCurrent => {
            (LoadMode::ConstantCurrent, CurrentKnee::Saturation)
        }
        ElectronicLoadMode::ConstantCurrentBlocking => {
            (LoadMode::ConstantCurrent, CurrentKnee::SaturationNoReverse)
        }
        ElectronicLoadMode::ConstantResistance => (LoadMode::ConstantResistance, CurrentKnee::Load),
        ElectronicLoadMode::ConstantPower => (LoadMode::ConstantPower, CurrentKnee::Load),
        ElectronicLoadMode::ConstantVoltage => (LoadMode::ConstantVoltage, CurrentKnee::Load),
    };
    let turn_on = match mode {
        LoadMode::ConstantVoltage => None,
        _ => turn_on,
    };
    Ok((
        LoadLaw {
            mode,
            knee,
            current_knee,
            slope,
            current_limit,
            turn_on,
        },
        latch && turn_on.is_some(),
    ))
}

/// Build one electronic load into `circuit`.
pub(super) fn build(
    circuit: &mut CircuitData,
    element: &Element,
    mode: ElectronicLoadMode,
    params: &[(String, Value)],
    temperature: Value,
) -> Result<(), SimulationError> {
    let [positive, negative, setpoint, ..] = element.nodes.as_slice() else {
        return Err(SimulationError::Circuit(format!(
            "electronic load {} needs two terminals and a setpoint node, found {} nodes",
            element.name,
            element.nodes.len()
        )));
    };
    let (law, latches) = law(element, mode, params)?;
    let terminals = crate::circuit::ElectronicLoadTerminals {
        name: element.name.clone(),
        law,
        positive: circuit.get_or_create_node(positive),
        negative: circuit.get_or_create_node(negative),
        setpoint: circuit.get_or_create_node(setpoint),
    };
    let model: Arc<dyn CodeModel> = Arc::new(LoadModel { law, latches });
    let ports = vec![
        XspicePort::DifferentialVoltage {
            pos: positive.clone(),
            neg: negative.clone(),
        },
        XspicePort::DifferentialVoltage {
            pos: setpoint.clone(),
            neg: "0".to_string(),
        },
        XspicePort::DifferentialCurrent {
            pos: positive.clone(),
            neg: negative.clone(),
        },
    ];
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
    circuit.electronic_loads.push(terminals);
    Ok(())
}

/// The compiled sink law of one load.
struct LoadModel {
    law: LoadLaw,
    /// Whether the load keeps sinking below its turn-on voltage once on. Its
    /// one state slot records whether it has turned on.
    latches: bool,
}

impl LoadModel {
    /// Whether the load evaluates as latched on, and the latch state the
    /// evaluation leaves. An operating point applies the turn-on gate and
    /// records whether the load is fully on; a transient step reads the
    /// accepted latch and closes it once the load is fully on; every other
    /// analysis reads the latch the operating point or transient left.
    fn latch(&self, ctx: &mut CmContext, voltage: Value) -> bool {
        if !self.latches {
            return false;
        }
        let on = if self.law.turned_on(voltage) {
            1.0
        } else {
            0.0
        };
        if ctx.is_dc_operating_point() {
            ctx.set_initial_state(0, on);
            false
        } else if ctx.is_transient() {
            let latched = ctx.state_prev(0) >= 0.5;
            ctx.set_state(0, if latched { 1.0 } else { on });
            latched
        } else {
            ctx.state_prev(0) >= 0.5
        }
    }

    fn sink(&self, ctx: &mut CmContext) -> Sink {
        let voltage = ctx.input("v");
        let setpoint = ctx.input("set");
        let latched = self.latch(ctx, voltage);
        self.law.sink(voltage, setpoint, latched)
    }

    /// The partials at the evaluation `ctx` holds, without touching its
    /// latch.
    fn partials(&self, ctx: &CmContext) -> Sink {
        let voltage = ctx.input("v");
        let setpoint = ctx.input("set");
        let latched = self.latches && !ctx.is_dc_operating_point() && ctx.state_prev(0) >= 0.5;
        self.law.sink(voltage, setpoint, latched)
    }
}

impl CodeModel for LoadModel {
    fn name(&self) -> &str {
        "ELECTRONIC_LOAD"
    }

    fn description(&self) -> &str {
        "electronic load"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::input("v", PortType::DifferentialVoltage),
                PortSpec::input("set", PortType::DifferentialVoltage),
                PortSpec::output("out", PortType::DifferentialCurrent),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        &[]
    }

    fn probe_writes_only_outputs(&self) -> bool {
        !self.latches
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        Ok(XspiceSmallSignalDescriptor::AffineAc)
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        if self.latches {
            XspiceCheckpointSupport::Serializable
        } else {
            XspiceCheckpointSupport::Stateless
        }
    }

    fn periodic_support(&self, _ctx: &CmContext) -> XspicePeriodicSupport {
        // A latch changes only once and never back, so over a periodic
        // steady state it is either open or closed throughout: the load is a
        // function of its inputs for the latch the run reached it with.
        XspicePeriodicSupport::Memoryless
    }

    /// The sink law gives its own slopes. A load that latches may change its
    /// law within a period, which the slopes do not say.
    fn partials_are_exact(&self) -> bool {
        !self.latches
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        if self.latches {
            ctx.allocate_states(1);
        }
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let sink = self.sink(ctx);
        ctx.set_output("out", sink.current);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        let sink = self.partials(ctx);
        vec![
            ("v".to_string(), sink.d_voltage),
            ("set".to_string(), sink.d_setpoint),
        ]
    }

    /// The card's AC magnitude is a small-signal current in every mode, as a
    /// bench load's analog-programming input is, so the setpoint source
    /// drives the output one to one.
    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        _frequency: Value,
    ) -> Vec<(String, Complex64)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        let sink = self.partials(ctx);
        vec![
            ("v".to_string(), Complex64::new(sink.d_voltage, 0.0)),
            ("set".to_string(), Complex64::new(1.0, 0.0)),
        ]
    }
}
