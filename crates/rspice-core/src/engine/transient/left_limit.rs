//! The row an event step publishes.
//!
//! At a physical event the step that ends there solved the incoming interval;
//! the event then carries the state through the instant, and the integration
//! leaves from that outgoing state, a right limit. SPICE publishes the left
//! limit, the solution of the step that ends there, as at any breakpoint. The
//! row is therefore composed from an ordinary acceptance of the step's own
//! solution on copies of the circuit and of the device histories, so its node
//! voltages, branch currents, derived currents and device values all come
//! from that one solution and its own companion state. Nothing the copies
//! accept is integrated from.
use super::*;

/// The accepted copies an event row is recorded from.
pub(super) struct LeftLimitRow {
    /// Boxed, so the row moves as a pointer through the transient driver.
    pub circuit: Box<crate::circuit::CircuitData>,
    pub solution: Vec<Value>,
    pub bjt: BjtTransientHistory,
    pub jfet: JfetTransientHistory,
    pub diode: DiodeTransientHistory,
    pub mosfet: MosfetTransientHistory,
    pub vdmos: VdmosTransientHistory,
    pub b3soi: B3SoiTransientHistory,
    pub bsim3: Bsim3TransientHistory,
    pub bsim4: Bsim4TransientHistory,
}

/// The event step as the ordinary acceptance would see it.
pub(super) struct LeftLimitStep<'a> {
    pub circuit: &'a crate::circuit::CircuitData,
    pub matrix: &'a mut crate::solver::StaticMatrix,
    pub incoming: &'a [Value],
    /// Sources and linear terms on the incoming side only.
    pub capacitor_load: Option<&'a NetworkLoad>,
    pub time: Value,
    pub dt: Value,
    pub coefficients: &'a CompanionCoefficients,
    pub xyce_one_step_order2: bool,
    pub baseline_diag_gmin: Value,
    pub initial_step: bool,
    pub final_step: bool,

    pub histories: TransientDeviceHistories<'a>,
    pub bsim4_trnqs_coeff: &'a CompanionCoefficients,
    /// The snapshots of the step's own trial; the event's are not used.
    pub snapshots: AcceptedReactiveSnapshots<'a>,
    pub breakpoints: &'a BreakpointManager,
    pub tstop: Value,
    pub pending_dynamic_breakpoints: &'a [Value],
}

impl Engine {
    pub(super) fn accept_left_limit_copy(
        &self,
        step: LeftLimitStep<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<LeftLimitRow, SimulationError> {
        let mut circuit = step.circuit.clone();
        let mut solution = step.incoming.to_vec();
        let mut bjt = step.histories.bjt.clone();
        let mut jfet = step.histories.jfet.clone();
        let mut diode = step.histories.diode.clone();
        let mut mosfet = step.histories.mosfet.clone();
        let mut vdmos = step.histories.vdmos.clone();
        let mut b3soi = step.histories.b3soi.clone();
        let mut bsim3 = step.histories.bsim3.clone();
        let mut bsim4 = step.histories.bsim4.clone();
        let mut breakpoints = step.breakpoints.empty_like();
        let mut pending_dynamic_breakpoints = step.pending_dynamic_breakpoints.to_vec();
        self.accept_transient_models(
            abort,
            &mut circuit,
            step.matrix,
            &mut solution,
            step.time,
            step.dt,
            step.coefficients,
            step.xyce_one_step_order2,
            false,
            step.baseline_diag_gmin,
            step.initial_step,
            step.final_step,
            Some(acceptance::NativeHistoryAcceptance {
                histories: TransientDeviceHistories {
                    bjt: &mut bjt,
                    jfet: &mut jfet,
                    diode: &mut diode,
                    mosfet: &mut mosfet,
                    vdmos: &mut vdmos,
                    b3soi: &mut b3soi,
                    bsim3: &mut bsim3,
                    bsim4: &mut bsim4,
                },
                bsim4_trnqs_coeff: step.bsim4_trnqs_coeff,
                snapshots: AcceptedReactiveSnapshots {
                    physical_event: None,

                    ..step.snapshots
                },
                scheduling: ReactiveBreakpointScheduling {
                    breakpoints: &mut breakpoints,
                    tstop: step.tstop,
                    voltage_reltol: self.voltage_reltol(),
                    current_abstol: self.current_abstol(),
                },
                sink: DynamicBreakpointSink {
                    pending_dynamic_breakpoints: &mut pending_dynamic_breakpoints,
                },
            }),
        )?;
        // Recover on the copy. Its other device histories were accepted
        // independently, without borrowing any live nonlinear state.
        if let Some(load) = step.capacitor_load {
            load.recover_capacitor_currents(&mut circuit, &solution);
        }
        Ok(LeftLimitRow {
            circuit: Box::new(circuit),
            solution,
            bjt,
            jfet,
            diode,
            mosfet,
            vdmos,
            b3soi,
            bsim3,
            bsim4,
        })
    }
}
