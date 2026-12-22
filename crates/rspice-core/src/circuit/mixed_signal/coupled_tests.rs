use super::*;

#[test]
fn event_checkpoint_topology_authenticates_elaborated_circuit_producers() {
    let (mut circuit, _, _, _) = fixture(crate::xspice::EvaluationPhase::AcceptedStep);
    circuit
        .xspice_event_checkpoint_topology(circuit.scheduler.mixed_digital_coordinator.as_ref())
        .unwrap();
    assert!(circuit.xspice_event_checkpoint_topology(None).is_err());
    // The rebuilt circuit cannot omit a producer still registered by its owner.
    circuit.xspice_instances = circuit.xspice_instances[1..].to_vec().into();
    assert!(
        circuit
            .xspice_event_checkpoint_topology(circuit.scheduler.mixed_digital_coordinator.as_ref())
            .is_err()
    );
}

use crate::xspice::event_scheduler::SchedulerLimits;
use crate::xspice::verilog::MixedSignalError;
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, ParamSpec, PortConnection, PortSpec, PortType,
    TransactionalContextResource, XspiceInstance,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct ProbeResource {
    value: Mutex<u64>,
    captures: AtomicUsize,
}
impl TransactionalContextResource for ProbeResource {
    fn capture_transaction_state(&self) -> CmResult<Vec<u8>> {
        self.captures.fetch_add(1, Ordering::Relaxed);
        Ok(self.value.lock().unwrap().to_le_bytes().to_vec())
    }
    fn restore_transaction_state(&self, bytes: &[u8]) -> CmResult<()> {
        *self.value.lock().unwrap() = u64::from_le_bytes(bytes.try_into().unwrap());
        Ok(())
    }
}
struct ResourceProbe {
    resource: Arc<ProbeResource>,
    ports: Vec<PortSpec>,
    phase: crate::xspice::EvaluationPhase,
    /// Whether an accepted step is evaluated too, for a fixture whose trials
    /// follow an accepted first step.
    accepts_steps: bool,
    /// What the model imposes on its output port. A voltage output is the
    /// case that makes the accepted step project its result back into the
    /// solution and settle the boundary again.
    output: f64,
}
impl CodeModel for ResourceProbe {
    fn name(&self) -> &str {
        "candidate_resource"
    }
    fn ports(&self) -> &[PortSpec] {
        &self.ports
    }
    fn parameters(&self) -> &[ParamSpec] {
        &[]
    }
    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.set_transactional_resource("counter", self.resource.clone());
        Ok(())
    }
    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        if ctx.evaluation_phase() != self.phase
            && !(self.accepts_steps
                && ctx.evaluation_phase() == crate::xspice::EvaluationPhase::AcceptedStep)
        {
            return Err(CmError::EvaluationError(
                "unexpected circuit evaluation phase".into(),
            ));
        }
        let resource = ctx
            .transactional_resource::<ProbeResource>("counter")?
            .unwrap();
        *resource.value.lock().unwrap() += 1;
        ctx.set_output("out", self.output);
        Ok(())
    }
}

fn compile_unstarted(
    source: &str,
    module: Option<&str>,
    instance: &str,
    nodes: &[usize],
    limits: SchedulerLimits,
) -> Result<MixedSignalHost, MixedSignalError> {
    let compiled = rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
    .compile_runtime(source, module)
    .unwrap();
    MixedSignalHost::from_compiled(
        instance,
        Arc::new(compiled.model),
        &compiled.canonical_ir,
        nodes,
        limits,
        &rspice_veriloga::NoPipelineControl,
    )
}

fn fixture(
    phase: crate::xspice::EvaluationPhase,
) -> (
    crate::CircuitData,
    crate::solver::StaticMatrix,
    Vec<f64>,
    Arc<ProbeResource>,
) {
    fixture_with(phase, false)
}

/// `voltage_output` gives the resource probe a branch-backed voltage output
/// instead of a current one, which is what makes an accepted step's
/// `project_xspice_voltage_outputs` move the solution and re-settle.
fn fixture_with(
    phase: crate::xspice::EvaluationPhase,
    voltage_output: bool,
) -> (
    crate::CircuitData,
    crate::solver::StaticMatrix,
    Vec<f64>,
    Arc<ProbeResource>,
) {
    fixture_accepting(phase, voltage_output, false)
}

/// [`fixture_with`], whose probe also evaluates accepted steps when
/// `accepts_steps` is set.
fn fixture_accepting(
    phase: crate::xspice::EvaluationPhase,
    voltage_output: bool,
    accepts_steps: bool,
) -> (
    crate::CircuitData,
    crate::solver::StaticMatrix,
    Vec<f64>,
    Arc<ProbeResource>,
) {
    let engine = crate::Engine::new(crate::SimulationConfig::default());
    let deck = crate::Netlist::parse("joint probe\nRp p 0 1k\nRtap tap 0 1k\nRin stimulus 0 1k\nRload loaded 0 1k\nRbad bad 0 1k\n.end\n").unwrap();
    let mut circuit = engine.build_circuit(&deck).unwrap();
    let p = circuit.get_node_by_name("p").unwrap();
    let tap = circuit.get_node_by_name("tap").unwrap();
    let stimulus = circuit.get_node_by_name("stimulus").unwrap();
    let loaded = circuit.get_node_by_name("loaded").unwrap();
    let bad = circuit.get_node_by_name("bad").unwrap();
    let trigger = circuit.get_or_create_node("trigger");
    let command = circuit.get_or_create_node("command");
    let bus = circuit.get_or_create_node("bus");
    let response = circuit.get_or_create_node("response");
    let mut first = compile_unstarted(
        r#"
module controller(p,trigger,response,command);
 inout p; electrical p; input trigger,response; wire trigger,response;
 output command; reg command,sampled; real analog_response;
 initial begin command=0; sampled=1; end
 always @(posedge trigger) begin
   command=1; #0 sampled=(analog_response>0.5); command<=0;
 end
 analog begin analog_response=response; I(p)<+sampled*1e-3; end
endmodule
"#,
        None,
        "controller",
        &[p],
        SchedulerLimits::default(),
    )
    .unwrap();
    first
        .add_adc_bridge("trigger", 0, (trigger, 0), 0.4, 0.6)
        .unwrap();
    first
        .add_adc_bridge("response", 0, (response, 0), 0.4, 0.6)
        .unwrap();
    first
        .add_dac_bridge("command", 0, (command, 0), 0.0, 1.0, 20.0)
        .unwrap();
    circuit.add_mixed_signal_host(first).unwrap();
    let mut second = compile_unstarted(
        r#"
module relay(tap,bad,input_bit,output_bit);
 inout tap,bad; electrical tap,bad;
 input input_bit; wire input_bit; output output_bit; wire output_bit;
 assign output_bit=input_bit;
 analog I(tap)<+V(tap)*1e-6+sqrt(1-V(bad))*1e-6;
endmodule
"#,
        None,
        "relay",
        &[tap, bad],
        SchedulerLimits::default(),
    )
    .unwrap();
    second
        .add_adc_bridge("input_bit", 0, (bus, 0), 0.4, 0.6)
        .unwrap();
    second
        .add_dac_bridge("output_bit", 0, (response, 0), 0.0, 1.0, 20.0)
        .unwrap();
    second
        .add_dac_bridge("output_bit", 0, (loaded, 0), 0.0, 1.0, 20.0)
        .unwrap();
    circuit.add_mixed_signal_host(second).unwrap();
    let resource = Arc::new(ProbeResource::default());
    let instances: Vec<(&str, Arc<dyn CodeModel>, Vec<PortConnection>)> = vec![
        (
            "Aadc",
            Arc::new(crate::xspice::models::AdcBridge),
            vec![
                PortConnection::AnalogVector(vec![stimulus]),
                PortConnection::DigitalVector(vec![trigger]),
            ],
        ),
        (
            "Ainv",
            Arc::new(crate::xspice::models::DigitalInverter),
            vec![
                PortConnection::Digital(command),
                PortConnection::Digital(bus),
            ],
        ),
        (
            "Aresource",
            Arc::new(ResourceProbe {
                resource: resource.clone(),
                phase,
                accepts_steps,
                output: if voltage_output { 0.75 } else { 0.0 },
                ports: vec![PortSpec::output(
                    "out",
                    if voltage_output {
                        PortType::Voltage
                    } else {
                        PortType::Current
                    },
                )],
            }),
            vec![PortConnection::Analog(p)],
        ),
    ];
    for (name, model, connections) in instances {
        let mut instance =
            XspiceInstance::new(name, model, connections, &[], &[], &[], &[]).unwrap();
        instance.init().unwrap();
        if voltage_output && name == "Aresource" {
            let branch = circuit.allocate_branch_named("Aresource#out");
            instance.set_output_branch(0, branch).unwrap();
        }
        circuit.add_xspice_instance(instance);
    }
    circuit
        .finalize_mixed_digital(
            &[trigger, command, bus, response].into_iter().collect(),
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    assert!(circuit.scheduler.mixed_xspice_bindings.is_some());
    circuit.begin_veriloga_analysis(2).unwrap();
    circuit.start_mixed_digital_execution().unwrap();
    let size = circuit.matrix_size();
    let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
    let matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries).unwrap();
    circuit.link_indices(&matrix);
    (circuit, matrix, vec![0.0; size], resource)
}

fn stamp(
    circuit: &mut crate::CircuitData,
    matrix: &mut crate::solver::StaticMatrix,
    solution: &[f64],
) -> Result<Vec<f64>, SimulationError> {
    matrix.values_mut().fill(0.0);
    let mut rhs = vec![0.0; solution.len()];
    circuit.stamp_transient_linear_direct(matrix, &mut rhs);
    circuit.stamp_mixed_transient_trial(
        &crate::abort_signal::NoAbort,
        matrix,
        &mut rhs,
        0.0,
        0.0,
        solution,
        XspiceCompanionPolicy {
            coefficients: &crate::numerics::integration::CompanionCoefficients::backward_euler(),
            xyce_one_step_order2: false,
        },
        true,
        false,
    )?;
    Ok(rhs)
}

/// A coupled code model's queued event is a scheduled activation, and the
/// classification names it as a code model.
///
/// The transient stepper's sub-minimum activation bound asks one question
/// after every accepted point — is anything scheduled close enough to be
/// setting the width of these steps, and whose is it — and a coupled deck has
/// two queues that can answer. Both are landed by the same fold
/// (`accepted_veriloga_event_time`), so both have to be classified by the same
/// one, or the points a code model paces are attributed to a Verilog-A module
/// that is not scheduling anything, or to nothing at all.
///
/// The event's *node* is deliberately not consulted: what the diagnostic needs
/// is the driver the kernel says queued the earliest event, which is a code
/// model instance whether or not that particular net is one of the shared
/// ones. The coupling is what makes the whole XSPICE queue landable.
#[test]
fn a_coupled_code_model_event_is_a_scheduled_activation_named_as_a_code_model() {
    const ACCEPTED: f64 = 1.0e-9;

    let (mut circuit, _matrix, _solution, _resource) =
        fixture(crate::xspice::EvaluationPhase::CircuitTrial);
    assert!(
        circuit.has_coupled_event_nets(),
        "the fixture's code models share event nets with its mixed instances"
    );
    let bus = circuit.get_node_by_name("bus").unwrap();

    // Whatever the mixed side has queued is the time to beat, so the fixture
    // does not depend on the coordinator's queue being empty. Rendered on the
    // spot rather than held: an owner borrows the circuit the next line has to
    // schedule into.
    let baseline = circuit
        .veriloga_scheduled_activation(ACCEPTED)
        .map(|(owner, target)| (owner.map(|owner| owner.subject()), target));
    let queued = baseline.as_ref().map_or(ACCEPTED + 1.0e-12, |(_, target)| {
        ACCEPTED + (target - ACCEPTED) / 2.0
    });

    circuit.scheduler.xspice_event_queue.make_mut().schedule(
        ACCEPTED - 1.0e-12,
        bus,
        "out",
        "apast",
        0,
        crate::xspice::EventValue::Digital(crate::xspice::DigitalValue::one()),
    );
    assert_eq!(
        circuit
            .veriloga_scheduled_activation(ACCEPTED)
            .map(|(owner, target)| (owner.map(|owner| owner.subject()), target)),
        baseline,
        "an event at or before the accepted point is not an activation after it"
    );
    // The settle drains the queue through the accepted point, which is what
    // makes its earliest remaining event the next activation.
    circuit
        .scheduler
        .xspice_event_queue
        .make_mut()
        .run_due_events(ACCEPTED, |_| {})
        .expect("one event on one net settles");

    circuit.scheduler.xspice_event_queue.make_mut().schedule(
        queued,
        bus,
        "out",
        "aring",
        0,
        crate::xspice::EventValue::Digital(crate::xspice::DigitalValue::zero()),
    );
    let (owner, target) = circuit
        .veriloga_scheduled_activation(ACCEPTED)
        .map(|(owner, target)| (owner.map(|owner| owner.subject()), target))
        .expect("a queued code-model event is a scheduled activation");
    assert_eq!(target, queued, "the earliest activation owns the point");
    assert_eq!(
        owner.as_deref(),
        Some("XSPICE code-model instance 'aring'"),
        "the code model is named as a code model, not as a Verilog-A/AMS instance"
    );
}

#[test]
fn coupled_circuit_probe_retains_adc_gate_feedback_then_restores_all_owners_and_resources() {
    let (mut circuit, mut matrix, mut solution, resource) =
        fixture(crate::xspice::EvaluationPhase::CircuitTrial);
    let p = circuit.get_node_by_name("p").unwrap() - 1;
    let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;
    let loaded = circuit.get_node_by_name("loaded").unwrap() - 1;
    let bad = circuit.get_node_by_name("bad").unwrap() - 1;
    let before = circuit.mixed_signal_hosts[0]
        .read_digital("sampled")
        .unwrap();
    for (input, expected_current) in [(0.0, -1e-3), (1.0, 0.0), (0.0, -1e-3), (1.0, 0.0)] {
        solution[stimulus] = input;
        let captures = resource.captures.load(Ordering::Relaxed);
        let rhs = stamp(&mut circuit, &mut matrix, &solution).unwrap();
        assert!(
            (rhs[p] - expected_current).abs() < 1e-15,
            "input={input}, rhs={:?}",
            rhs
        );
        let index = matrix.get_index(loaded, loaded).unwrap().offset();
        let conductance = matrix.values_mut()[index];
        assert!(
            (conductance - 0.051).abs() < 1e-15,
            "native 1k load and 20 ohm D/A remain physical"
        );
        assert!((rhs[loaded] / conductance - 1000.0 / 1020.0).abs() < 1e-14);
        assert_eq!(*resource.value.lock().unwrap(), 0);
        assert_eq!(
            resource.captures.load(Ordering::Relaxed),
            captures + 1,
            "one undo image covers all XSPICE Active waves"
        );
        assert_eq!(
            circuit.mixed_signal_hosts[0]
                .read_digital("sampled")
                .unwrap(),
            before
        );
        assert!(
            circuit
                .scheduler
                .xspice_event_values
                .digital_drivers
                .is_empty()
        );
        assert!(
            circuit
                .scheduler
                .xspice_event_queue
                .next_event_time()
                .is_none()
        );
        assert!(circuit.scheduler.mixed_digital_coordinator.is_some());
    }
    solution[bad] = 2.0;
    assert!(
        stamp(&mut circuit, &mut matrix, &solution).is_err(),
        "late analog stamping refuses the candidate"
    );
    assert_eq!(*resource.value.lock().unwrap(), 0);
    assert_eq!(circuit.mixed_signal_hosts.len(), 2);
    assert_eq!(
        circuit.mixed_signal_hosts[0]
            .read_digital("sampled")
            .unwrap(),
        before
    );
    assert!(
        circuit
            .scheduler
            .xspice_event_values
            .digital_drivers
            .is_empty()
    );
    solution[bad] = 0.0;
    let rhs = stamp(&mut circuit, &mut matrix, &solution).unwrap();
    assert!(rhs[p].abs() < 1e-15);
}

#[test]
fn coupled_acceptance_refusal_restores_shared_drivers_models_and_resources_before_retry() {
    let (mut circuit, _, mut solution, resource) =
        fixture(crate::xspice::EvaluationPhase::AcceptedStep);
    let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;
    solution[stimulus] = 1.0;
    let before = circuit.mixed_signal_hosts[0]
        .read_digital("sampled")
        .unwrap();
    circuit.configure_event_traces(&vec![true; circuit.num_nodes()]);
    let mut trace_points = Vec::new();
    let coeff = crate::numerics::integration::CompanionCoefficients::backward_euler();
    for refuse in [true, true, false] {
        let rollback = circuit.capture_xspice_acceptance();
        let captures = resource.captures.load(Ordering::Relaxed);
        let mut projected = Vec::new();
        let result = circuit.accept_mixed_transient_with(
            &crate::abort_signal::NoAbort,
            0.0,
            0.0,
            &mut solution,
            XspiceCompanionPolicy {
                coefficients: &coeff,
                xyce_one_step_order2: false,
            },
            true,
            false,
            Some(rollback.resources()),
            true,
            &mut projected,
            |_, _, _, history| {
                assert!(history.unwrap().iter().all(|value| value.is_finite()));
                assert!(
                    *resource.value.lock().unwrap() > 0,
                    "external candidate must have advanced before native preparation"
                );
                if refuse {
                    Err(SimulationError::Circuit(
                        "injected late native preparation refusal".into(),
                    ))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(resource.captures.load(Ordering::Relaxed), captures + 1);
        assert_eq!(circuit.mixed_signal_hosts.len(), 2);
        assert!(circuit.scheduler.mixed_digital_coordinator.is_some());
        if refuse {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("late native preparation refusal")
            );
            for (index, value) in projected.into_iter().rev() {
                solution[index] = value;
            }
            circuit.restore_xspice_acceptance(rollback).unwrap();
            circuit.drain_event_changes(&mut trace_points);
            assert!(
                trace_points.is_empty(),
                "rejected events escaped: {trace_points:?}"
            );
            assert_eq!(*resource.value.lock().unwrap(), 0);
            assert_eq!(
                circuit.mixed_signal_hosts[0]
                    .read_digital("sampled")
                    .unwrap(),
                before
            );
            assert!(
                circuit
                    .scheduler
                    .xspice_event_values
                    .digital_drivers
                    .is_empty()
            );
            assert!(
                circuit
                    .scheduler
                    .xspice_event_queue
                    .next_event_time()
                    .is_none()
            );
        } else {
            result.unwrap();
            circuit.commit_xspice_acceptance(rollback);
            circuit.drain_event_changes(&mut trace_points);
            assert!(
                !trace_points.is_empty(),
                "accepted trial must retain its events"
            );
            crate::xspice::event_trace::settle_trace_points(&mut trace_points);
            let bus_node = circuit.get_node_by_name("bus").unwrap();
            let bus_changes: Vec<_> = trace_points
                .iter()
                .filter(|point| point.node == bus_node)
                .collect();
            assert_eq!(
                bus_changes.len(),
                1,
                "retry duplicated trace entries: {trace_points:?}"
            );
            assert_eq!(bus_changes[0].time, 0.0);
            assert_eq!(
                bus_changes[0].value,
                crate::xspice::EventValue::Digital(crate::xspice::DigitalValue::one())
            );
            assert!(*resource.value.lock().unwrap() > 0);
            assert_eq!(
                circuit.mixed_signal_hosts[0]
                    .read_digital("sampled")
                    .unwrap(),
                "0"
            );
            let mut snapshot = Vec::new();
            circuit.fill_xspice_digital_snapshot(&mut snapshot);
            assert!(
                snapshot.windows(2).all(|pair| pair[0].0 < pair[1].0),
                "shared nodes have exactly one snapshot owner: {snapshot:?}"
            );
            let bus = circuit.get_node_by_name("bus").unwrap();
            assert_eq!(
                snapshot
                    .iter()
                    .find(|(node, _)| *node == bus)
                    .unwrap()
                    .1
                    .state,
                crate::xspice::DigitalState::One
            );
        }
    }
}

/// One accepted step is one accepted-phase evaluation of each code model, even
/// when the candidate's own voltage output moves the solution under it.
///
/// The accepted step settles the shared boundary, projects every XSPICE
/// voltage output into the solution, and settles again if that moved anything
/// — which is right, because an A/D bridge or a model input reading the moved
/// row now holds a stale value. What is not right is re-running every *other*
/// instance's `AcceptedStep` body at the same timepoint: an accepted-phase
/// evaluation is where a code model requests its breakpoints, writes a
/// transactional resource and advances whatever external state it owns, and
/// none of that undoes itself on a second call. The resource counter here is
/// the smallest witness of that class, and the deck is arranged so the second
/// settle pass has nothing new to tell the probe.
#[test]
fn coupled_acceptance_evaluates_each_model_once_across_a_voltage_projection() {
    let (mut circuit, _, mut solution, resource) =
        fixture_with(crate::xspice::EvaluationPhase::AcceptedStep, true);
    let p = circuit.get_node_by_name("p").unwrap() - 1;
    let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;
    solution[stimulus] = 1.0;
    let coeff = crate::numerics::integration::CompanionCoefficients::backward_euler();
    for (accepted, time, dt) in [(1_u64, 0.0, 0.0), (2, 1e-9, 1e-9)] {
        // The converged candidate is not the model's imposed output, which is
        // what leaves the projection something to move.
        solution[p] = 0.0;
        let rollback = circuit.capture_xspice_acceptance();
        let mut projected = Vec::new();
        crate::xspice::settle_cost::reset();
        circuit
            .accept_mixed_transient_with(
                &crate::abort_signal::NoAbort,
                time,
                dt,
                &mut solution,
                XspiceCompanionPolicy {
                    coefficients: &coeff,
                    xyce_one_step_order2: false,
                },
                time == 0.0,
                false,
                Some(rollback.resources()),
                false,
                &mut projected,
                |_, _, _, _| Ok(()),
            )
            .unwrap();
        circuit.commit_xspice_acceptance(rollback);
        let counts = crate::xspice::settle_cost::counts();
        eprintln!("accepted step at t={time:e}: {counts:?}, projected={projected:?}");
        assert!(
            !projected.is_empty(),
            "the probe's voltage output has to move the solution, or this pins nothing"
        );
        assert!(
            (solution[p] - 0.75).abs() < 1e-15,
            "the projection must still reach the solution: {}",
            solution[p]
        );
        assert_eq!(
            *resource.value.lock().unwrap(),
            accepted,
            "each accepted step must evaluate the probe exactly once; a second \
             evaluation is a projection pass re-running an accepted-phase body \
             that has already run at this timepoint"
        );
    }
}

/// The linked digital host is deep-copied once per trial that writes it, and
/// no more.
///
/// `mixed_trial_copy_ratchet` in `xspice::verilog::mixed` pins the standalone
/// host, whose rollback image is copied only when something is due. The
/// coordinator's is a different measurement: once an XSPICE instance is
/// enrolled on a shared net every Newton trial runs the causal lane at its
/// endpoint. That lane copies the image only when the host has something due
/// or the participant writes; a quiet endpoint holds its event clock beside
/// the shared image instead (see `a_quiet_endpoint_settle_answers_as_the_copying_one`).
/// These trials run at `t = 0`, where the initial blocks are due in every one,
/// so each takes its copy. That is the cost pinned here: one image of the
/// shared host per trial, plus one per model view whose published values
/// moved. A change that makes it two per trial has doubled the per-iteration
/// cost of every coupled deck, and nothing else in the suite would notice.
#[test]
fn coupled_trial_copy_ratchet() {
    const TRIALS: u64 = 8;
    // Measured, not chosen: three per trial on this fixture — one image of the
    // coordinator's shared host, taken by the causal lane every trial runs,
    // and one of each of the two instances' signal views, taken when
    // `synchronize` copies a value the shared settle moved. Read the note
    // above before moving it.
    const EXPECTED_COPIES: u64 = 3 * TRIALS;

    let (mut circuit, mut matrix, mut solution, _) =
        fixture(crate::xspice::EvaluationPhase::CircuitTrial);
    let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;
    crate::xspice::settle_cost::reset();
    for index in 0..TRIALS {
        // Alternating, so the A/D bridge really publishes rather than pinning
        // the cost of a boundary that never moves.
        solution[stimulus] = if index % 2 == 0 { 0.0 } else { 1.0 };
        stamp(&mut circuit, &mut matrix, &solution).unwrap();
    }
    let counts = crate::xspice::settle_cost::counts();
    eprintln!("{TRIALS} coupled Newton trials: {counts:?}");
    assert_eq!(
        counts.mixed_trial_deep_copies, EXPECTED_COPIES,
        "{TRIALS} coupled trials took {} mixed rollback deep copies, against \
         {EXPECTED_COPIES}. A rise is a per-Newton-iteration cost regression on \
         every coupled deck; a fall means either the trial genuinely stopped \
         needing the image or the work moved somewhere nothing counts it.",
        counts.mixed_trial_deep_copies
    );
}

/// An endpoint settle that leaves the shared host uncopied answers exactly as
/// the copying settle it replaces: the same stamps at every trial, through
/// trials whose boundary holds and trials whose boundary moves, and fewer
/// copies.
///
/// The trials run after an accepted first step, at a time no digital timer is
/// due at. At `t = 0` the initial blocks are due in every trial, so the host
/// is written before its endpoint and there is no quiet endpoint to take.
#[test]
fn a_quiet_endpoint_settle_answers_as_the_copying_one() {
    use crate::xspice::verilog::COPY_EVERY_ENDPOINT;
    let coeff = crate::numerics::integration::CompanionCoefficients::backward_euler();
    let companion = || XspiceCompanionPolicy {
        coefficients: &coeff,
        xyce_one_step_order2: false,
    };
    let run = |copy_every: bool| {
        COPY_EVERY_ENDPOINT.with(|flag| flag.set(copy_every));
        let (mut circuit, mut matrix, mut solution, _) =
            fixture_accepting(crate::xspice::EvaluationPhase::CircuitTrial, false, true);
        let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;
        let rollback = circuit.capture_xspice_acceptance();
        circuit
            .accept_mixed_transient_with(
                &crate::abort_signal::NoAbort,
                0.0,
                0.0,
                &mut solution,
                companion(),
                true,
                false,
                Some(rollback.resources()),
                false,
                &mut Vec::new(),
                |_, _, _, _| Ok(()),
            )
            .unwrap();
        circuit.commit_xspice_acceptance(rollback);
        crate::xspice::settle_cost::reset();
        let mut stamps = Vec::new();
        for level in [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0] {
            solution[stimulus] = level;
            matrix.values_mut().fill(0.0);
            let mut rhs = vec![0.0; solution.len()];
            circuit.stamp_transient_linear_direct(&mut matrix, &mut rhs);
            circuit
                .stamp_mixed_transient_trial(
                    &crate::abort_signal::NoAbort,
                    &mut matrix,
                    &mut rhs,
                    1e-9,
                    1e-9,
                    &solution,
                    companion(),
                    false,
                    false,
                )
                .unwrap();
            stamps.push((
                rhs.iter().map(|value| value.to_bits()).collect::<Vec<_>>(),
                matrix
                    .values_mut()
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>(),
            ));
        }
        COPY_EVERY_ENDPOINT.with(|flag| flag.set(false));
        (
            stamps,
            crate::xspice::settle_cost::counts().mixed_trial_deep_copies,
        )
    };
    let (copying, copied) = run(true);
    let (quiet, quiet_copies) = run(false);
    assert_eq!(
        quiet, copying,
        "the quiet settle must stamp what the copying one stamps"
    );
    assert!(
        quiet_copies < copied,
        "{quiet_copies} copies with quiet endpoints against {copied} without"
    );
}

/// A mixed Verilog-AMS host is an event-driven boundary, exactly as an XSPICE
/// event-driven code model is.
///
/// The transient recovery path disarms `is_excessive_quiet_force_candidate`
/// and `is_stagnant_force_candidate` on a circuit whose analog solution can be
/// stepped by a digital edge. Both guards reason from
/// `max_expected_source_delta`, which sees only the analog independent
/// sources; a mixed host's D/A bridge steps the solution at an edge no source
/// delta predicts, so it belongs on the same side of that classification even
/// though the deck carries no XSPICE instance at all.
/// An instance that is only a view of the shared store takes no trial past
/// time zero, and its own delays still move it on time: its processes run on
/// the circuit's shared wheel, which wakes the circuit at their instants, not
/// in the trial it skips. Here nothing but those delays moves it — it has no
/// input — and the relay ahead of it, which takes every trial, carries its
/// outputs onto analog nets.
#[test]
fn an_instance_that_takes_no_trial_still_moves_at_its_own_delays() {
    let folder = std::env::temp_dir().join(format!("rspice_view_only_{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("scratch folder");
    let relay = folder.join("relay.v");
    let generator = folder.join("gen.v");
    std::fs::write(
        &relay,
        "`timescale 1ns/1ps\n\
         module relay(a, b, ya, yb);\n\
         \x20 input a, b; output ya, yb;\n\
         \x20 assign ya = a;\n\
         \x20 assign yb = b;\n\
         endmodule\n",
    )
    .expect("write relay");
    std::fs::write(
        &generator,
        "`timescale 1ns/1ps\n\
         module gen(q, r);\n\
         \x20 output reg q, r;\n\
         \x20 initial begin\n\
         \x20   q = 0; r = 0;\n\
         \x20   #3 q = 1;\n\
         \x20   r <= #2.5 1'b1;\n\
         \x20   #4 q = 0;\n\
         \x20 end\n\
         \x20 always @(negedge q) r <= #1.25 1'b0;\n\
         endmodule\n",
    )
    .expect("write generator");
    let spell = |path: &std::path::Path| path.display().to_string().replace('\\', "/");
    let deck = format!(
        "* a view moved only by its own delays\n\
         .hdl \"{}\"\n\
         .hdl \"{}\"\n\
         .param vcc=1\n\
         xrelay q r ya yb relay\n\
         xgen q r gen\n\
         rya ya 0 1k\n\
         ryb yb 0 1k\n\
         .tran 10p 12n\n\
         .end\n",
        spell(&relay),
        spell(&generator)
    );
    let netlist = crate::Netlist::parse(&deck).expect("deck parses");
    let engine = crate::engine::Engine::default().resolved_for_netlist(&netlist);
    let circuit = engine.build_circuit(&netlist);
    let result = engine.run_tran(&netlist, 12e-9, 10e-12);
    let _ = std::fs::remove_dir_all(&folder);
    let circuit = circuit.expect("circuit builds");
    let views: Vec<bool> = circuit
        .mixed_signal_hosts
        .iter()
        .map(crate::xspice::verilog::MixedSignalHost::is_view_only)
        .collect();
    assert_eq!(
        views,
        [false, true],
        "the relay converts; the generator is a view"
    );
    let result = result.expect("the run completes");
    let edges = |node: &str| -> Vec<f64> {
        let trace = result
            .digital_traces
            .iter()
            .find(|trace| trace.node_name.eq_ignore_ascii_case(node))
            .unwrap_or_else(|| panic!("no trace of {node}"));
        let mut edges = Vec::new();
        let mut last = None;
        for point in &trace.points {
            let state = point.value.state;
            if last.is_some_and(|last| last != state) {
                edges.push(point.time);
            }
            last = Some(state);
        }
        edges
    };
    for (node, expected) in [
        ("q", [3e-9, 7e-9]),
        ("ya", [3e-9, 7e-9]),
        ("r", [5.5e-9, 8.25e-9]),
        ("yb", [5.5e-9, 8.25e-9]),
    ] {
        let moved = edges(node);
        assert!(
            moved.len() == expected.len()
                && moved
                    .iter()
                    .zip(expected)
                    .all(|(at, want)| (at - want).abs() < 1e-15),
            "{node} moved at {moved:?}, not {expected:?}"
        );
    }
}

/// A module's event restarts the analog step that lands on it only if it can
/// reach an analog output (`lookahead.rs`): a clock read by a D/A bridge, by
/// a buffer feeding one, or by a module whose output a converter carries
/// onto a resistor keeps the restart, a tenth of the interrupted step; one
/// read only by a buffer feeding nothing analog lands, and the step after it
/// is the controller's, about the step before it. Every deck's clock moves at
/// the same instants.
#[test]
fn a_module_event_restarts_the_step_only_where_it_reaches_an_analog_output() {
    let folder = std::env::temp_dir().join(format!("rspice_event_reach_{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("scratch folder");
    let generator = folder.join("gen.v");
    let relay = folder.join("relay.v");
    std::fs::write(
        &generator,
        "`timescale 1ns/1ps\n\
         module gen(q);\n\
         \x20 output reg q;\n\
         \x20 initial q = 0;\n\
         \x20 always #5 q = ~q;\n\
         endmodule\n",
    )
    .expect("write generator");
    std::fs::write(
        &relay,
        "`timescale 1ns/1ps\n\
         module relay(a, y);\n\
         \x20 input a; output y;\n\
         \x20 assign y = a;\n\
         endmodule\n",
    )
    .expect("write relay");
    let spell = |path: &std::path::Path| path.display().to_string().replace('\\', "/");
    let buffer = "abuf q qd buf\n.model buf d_buffer(rise_delay=1n fall_delay=1n)\n";
    let bridge = |net: &str| {
        format!(
            "adac [{net}] [qa] dac\n\
             .model dac dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=1n)\n\
             rqa qa 0 1k\n"
        )
    };
    let decks = [
        ("a buffer feeding nothing analog", buffer.to_string(), false),
        ("a D/A bridge", bridge("q"), true),
        (
            "a buffer feeding a D/A bridge",
            format!("{buffer}{}", bridge("qd")),
            true,
        ),
        (
            "a module whose output a converter carries",
            format!(".hdl \"{}\"\nxrelay q y relay\nry y 0 1k\n", spell(&relay)),
            true,
        ),
    ];
    let engine = crate::engine::Engine::default();
    let mut runs = Vec::new();
    for (reader, cards, _) in &decks {
        let deck = format!(
            "* a clock read by {reader}\n\
             .hdl \"{}\"\n\
             xgen q gen\n\
             {cards}\
             v1 a 0 1\n\
             r1 a 0 1k\n\
             .tran 1n 22n\n\
             .end\n",
            spell(&generator)
        );
        let netlist = crate::Netlist::parse(&deck).expect("deck parses");
        let engine = engine.resolved_for_netlist(&netlist);
        runs.push(engine.run_tran(&netlist, 22e-9, 1e-9));
    }
    let _ = std::fs::remove_dir_all(&folder);
    for ((reader, _, restarts), run) in decks.iter().zip(runs) {
        let result = run.unwrap_or_else(|error| panic!("{reader}: the run fails: {error}"));
        let trace = result
            .digital_traces
            .iter()
            .find(|trace| trace.node_name.eq_ignore_ascii_case("q"))
            .unwrap_or_else(|| panic!("{reader}: no trace of q"));
        let edges: Vec<f64> = trace
            .points
            .windows(2)
            .filter(|pair| pair[0].value.state != pair[1].value.state)
            .map(|pair| pair[1].time)
            .collect();
        assert!(
            edges.len() == 4
                && edges
                    .iter()
                    .zip([5e-9, 10e-9, 15e-9, 20e-9])
                    .all(|(at, want)| (at - want).abs() < 1e-15),
            "{reader}: q moved at {edges:?}"
        );
        let time = &result.time;
        for edge in edges {
            let landed = time
                .iter()
                .position(|at| (at - edge).abs() < 1e-15)
                .unwrap_or_else(|| panic!("{reader}: no point at the edge at {edge:e} s"));
            let (before, after) = (
                time[landed - 1] - time[landed - 2],
                time[landed + 1] - time[landed],
            );
            if *restarts {
                assert!(
                    after <= 0.2 * before,
                    "{reader}: the step after the edge at {edge:e} s is {after:e} s, no restart from {before:e} s"
                );
            } else {
                assert!(
                    after >= 0.5 * before,
                    "{reader}: the step after the edge at {edge:e} s is {after:e} s, a restart from {before:e} s"
                );
            }
        }
    }
}

#[test]
fn a_mixed_host_is_an_event_driven_boundary() {
    let engine = crate::Engine::new(crate::SimulationConfig::default());
    let deck = crate::Netlist::parse("mixed boundary\nRp p 0 1k\nRq q 0 1k\n.end\n").unwrap();
    let mut circuit = engine.build_circuit(&deck).unwrap();
    assert!(
        !circuit.has_event_driven_boundaries(),
        "a resistor network is stepped only by its independent sources"
    );
    let p = circuit.get_node_by_name("p").unwrap();
    let q = circuit.get_node_by_name("q").unwrap();
    let mut host = compile_unstarted(
        r#"
module toggler(p,y);
 inout p; electrical p; output y; reg y;
 initial y=0;
 always #5 y=~y;
 analog I(p)<+V(p)*1e-6;
endmodule
"#,
        None,
        "xtoggle",
        &[p],
        SchedulerLimits::default(),
    )
    .unwrap();
    host.add_dac_bridge("y", 0, (q, 0), 0.0, 3.3, 20.0).unwrap();
    circuit.add_mixed_signal_host(host).unwrap();
    assert!(
        !circuit.has_xspice_event_driven_devices(),
        "the deck carries no XSPICE instance to classify it"
    );
    assert!(
        circuit.has_event_driven_boundaries(),
        "a D/A bridge steps the analog solution at a digital edge"
    );
}

/// A mixed module's D/A output is outside the generic voltage-LTE norm and
/// inside the force-accept protection, exactly as an XSPICE bridge output is.
///
/// The two sets answer the same question about the same node from opposite
/// sides: the level at a digital edge is imposed by the discrete half, so the
/// truncation estimator must not read the jump as error it can shrink a step
/// out of, and the force-accept limiter must not clip it back toward the level
/// it left. The analog terminal `p` is the control: it is solved for like any
/// other node and must stay in both.
#[test]
fn a_mixed_hosts_dac_output_leaves_voltage_lte_and_joins_force_accept_protection() {
    let engine = crate::Engine::new(crate::SimulationConfig::default());
    let deck = crate::Netlist::parse("mixed boundary\nRp p 0 1k\nRq q 0 1k\n.end\n").unwrap();
    let mut circuit = engine.build_circuit(&deck).unwrap();
    let p = circuit.get_node_by_name("p").unwrap();
    let q = circuit.get_node_by_name("q").unwrap();
    assert!(
        circuit.transient_voltage_lte_excluded_nodes().is_empty(),
        "a resistor network owns no step-history semantics anywhere"
    );
    assert!(
        !circuit.force_accept_protected_nodes()[q - 1],
        "nothing imposes a level on q before the module is instantiated"
    );

    let mut host = compile_unstarted(
        r#"
module toggler(p,y);
 inout p; electrical p; output y; reg y;
 initial y=0;
 always #5 y=~y;
 analog I(p)<+V(p)*1e-6;
endmodule
"#,
        None,
        "xtoggle",
        &[p],
        SchedulerLimits::default(),
    )
    .unwrap();
    host.add_dac_bridge("y", 0, (q, 0), 0.0, 3.3, 20.0).unwrap();
    circuit.add_mixed_signal_host(host).unwrap();

    assert_eq!(
        circuit.transient_voltage_lte_excluded_nodes(),
        vec![q - 1],
        "the D/A output, and only it, leaves the voltage-LTE norm"
    );
    let protected = circuit.force_accept_protected_nodes();
    assert!(
        protected[q - 1],
        "a force-accepted point must keep the level the D/A bridge imposes"
    );
    assert!(
        !protected[p - 1],
        "the module's analog terminal is solved for, not imposed"
    );
}

/// A coupled deck whose HDL wheel holds a timer and whose code-model queue can
/// be given one beside it, for the questions the analog stepper asks the
/// discrete half.
///
/// `xtick`'s initial block schedules an activation at tick 3 and nothing else,
/// so the wheel's answer is a fixed, exactly representable instant. `ainv`
/// reads the module's discrete output and drives the net the module reads
/// back, which is what makes the whole code-model queue a lane the stepper
/// lands points for.
fn activation_fixture() -> crate::CircuitData {
    let engine = crate::Engine::new(crate::SimulationConfig::default());
    let deck = crate::Netlist::parse("activation lanes\nRp p 0 1k\n.end\n").unwrap();
    let mut circuit = engine.build_circuit(&deck).unwrap();
    let p = circuit.get_node_by_name("p").unwrap();
    let q = circuit.get_or_create_node("q");
    let inverted = circuit.get_or_create_node("inverted");
    let mut host = compile_unstarted(
        r#"
module ticker(p,q,back);
 inout p; electrical p; output q; reg q; input back; wire back; reg spun;
 initial begin q=1'b0; spun=1'b0; #3 spun=1'b1; end
 analog I(p)<+V(p)*1e-6;
endmodule
"#,
        None,
        "xtick",
        &[p],
        SchedulerLimits::default(),
    )
    .unwrap();
    host.add_dac_bridge("q", 0, (q, 0), 0.0, 3.3, 20.0).unwrap();
    host.add_adc_bridge("back", 0, (inverted, 0), 0.4, 0.6)
        .unwrap();
    circuit.add_mixed_signal_host(host).unwrap();
    let mut instance = XspiceInstance::new(
        "ainv",
        Arc::new(crate::xspice::models::DigitalInverter),
        vec![
            PortConnection::Digital(q),
            PortConnection::Digital(inverted),
        ],
        &[],
        &[],
        &[],
        &[],
    )
    .unwrap();
    instance.init().unwrap();
    circuit.add_xspice_instance(instance);
    circuit
        .finalize_mixed_digital(
            &[q, inverted].into_iter().collect(),
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    circuit.begin_veriloga_analysis(2).unwrap();
    circuit.start_mixed_digital_execution().unwrap();
    // Accept the run's first point, as the transient stepper does. Until tick
    // zero has run, every process is pending *at* tick zero and that is the
    // only thing either lane has queued — nothing ahead of an accepted point
    // for the fold to be asked about. Running it leaves the module blocked on
    // its `#3`, which is the activation this fixture exists to hold.
    let size = circuit.matrix_size();
    let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
    let matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries).unwrap();
    circuit.link_indices(&matrix);
    let mut solution = vec![0.0; size];
    let coefficients = crate::numerics::integration::CompanionCoefficients::backward_euler();
    let rollback = circuit.capture_xspice_acceptance();
    let mut projected = Vec::new();
    circuit
        .accept_mixed_transient_with(
            &crate::abort_signal::NoAbort,
            0.0,
            0.0,
            &mut solution,
            XspiceCompanionPolicy {
                coefficients: &coefficients,
                xyce_one_step_order2: false,
            },
            true,
            false,
            Some(rollback.resources()),
            false,
            &mut projected,
            |_, _, _, _| Ok(()),
        )
        .expect("the run's first point settles");
    circuit.commit_xspice_acceptance(rollback);
    circuit
}

/// The scheduler answers "what is next" the way the three callers each used to
/// fold it for themselves, on every lane and every tie.
///
/// Three folds read the same two queues before this: the landing target in
/// `engine::transient::accepted_veriloga_event_time`, the runtime breakpoint
/// list in `engine::transient::breakpoints`, and the sub-minimum schedule
/// bound in `CircuitData::veriloga_scheduled_activation`. They disagreed on
/// purpose — one filters the wheel by the solver's floor, one takes the
/// code-model queue coupled or not, one names the owner — and a single answer
/// is only legitimate if each of those differences survives as a stated rule
/// rather than as three copies of the fold. So this asserts the rules: the
/// earliest wins, a tie goes to the wheel, the floor filter drops only the
/// wheel's lane, an uncoupled queue is not an activation at all, and every
/// owner is named as the kind of thing it is.
#[test]
fn one_fold_answers_the_activation_each_caller_used_to_fold_for_itself() {
    use crate::circuit::ActivationLanes;

    let mut circuit = activation_fixture();
    assert!(
        circuit.has_coupled_event_nets(),
        "the inverter shares an event net with the module"
    );
    let inverted = circuit.get_node_by_name("inverted").unwrap();

    // The wheel alone: the tick-3 activation, named by the instance whose
    // process holds it. This is the runtime breakpoint list's HDL entry.
    // Rendered on the spot rather than held: an owner borrows the circuit the
    // lines below have to schedule into.
    let (wheel_owner, wheel) = {
        let activation = circuit
            .next_hdl_activation()
            .expect("the wheel is readable")
            .expect("the initial block scheduled its tick-3 activation");
        (
            activation.owner.map(|owner| owner.subject()),
            activation.seconds(),
        )
    };
    assert_eq!(
        (wheel / 1.0e-9).round() as u64,
        3,
        "the module scheduled at tick 3, got {wheel:e}"
    );
    assert_eq!(
        wheel_owner.as_deref(),
        Some("Verilog-A/AMS instance 'xtick'"),
        "the wheel names the instance that owns the process"
    );
    // The opening accepted point may leave the inverter's own first output in
    // the code-model queue. Drain it, so that what the fold answers below is
    // what this test queued rather than what the fixture came up with.
    for _ in 0..8 {
        let Some(due) = circuit.next_xspice_activation().map(|a| a.seconds()) else {
            break;
        };
        assert!(
            due < wheel / 4.0,
            "the fixture's opening code-model events must fall well inside the \
             module's first activation, got {due:e} against {wheel:e}"
        );
        circuit
            .scheduler
            .xspice_event_queue
            .make_mut()
            .run_due_events(due, |_| {})
            .expect("the opening code-model events settle");
    }
    assert_eq!(
        circuit.next_xspice_activation().map(|a| a.seconds()),
        None,
        "no code model has queued anything the fold has to account for yet"
    );
    // The one fold, rendered so that two answers can be compared.
    fn folded(
        circuit: &crate::CircuitData,
        lanes: crate::circuit::ActivationLanes,
    ) -> Option<(Option<String>, f64)> {
        circuit
            .next_activation(lanes)
            .expect("both lanes are readable")
            .map(|activation| {
                (
                    activation.owner.map(|owner| owner.subject()),
                    activation.seconds(),
                )
            })
    }

    // The sub-minimum schedule bound's own question, which folds the analog
    // lanes beside the two discrete ones.
    fn bound(circuit: &crate::CircuitData, accepted: f64) -> Option<(Option<String>, f64)> {
        circuit
            .veriloga_scheduled_activation(accepted)
            .map(|(owner, target)| (owner.map(|owner| owner.subject()), target))
    }
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(0.0)),
        bound(&circuit, 0.0),
        "one wheel activation and an empty queue fold to the same answer"
    );

    // The landing question, on the wheel alone: an activation the stepper has
    // no legal interval to is left to the module that is coalescing it, and
    // the test is `due - accepted >= floor` rather than a strict inequality.
    assert_eq!(
        folded(&circuit, ActivationLanes::landing(0.0, wheel)).map(|(_, at)| at),
        Some(wheel),
        "an activation exactly one floor away is still one to land on"
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::landing(0.0, wheel * 1.5)),
        None,
        "an activation inside the floor is no landing target"
    );

    // A code-model event after it: the wheel still owns the point.
    let later = wheel * 2.0;
    circuit.scheduler.xspice_event_queue.make_mut().schedule(
        later,
        inverted,
        "out",
        "alate",
        0,
        crate::xspice::EventValue::Digital(crate::xspice::DigitalValue::one()),
    );
    assert_eq!(
        circuit.next_xspice_activation().map(|a| a.seconds()),
        Some(later),
        "the code-model lane reaches the breakpoint list on its own"
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(0.0)),
        Some((Some("Verilog-A/AMS instance 'xtick'".to_string()), wheel)),
        "the earliest activation owns the point, whichever queue holds it"
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(0.0)),
        bound(&circuit, 0.0)
    );

    // A code-model event at exactly the wheel's instant: the tie goes to the
    // wheel, which is the landed same-instant order across the two kernels.
    circuit.scheduler.xspice_event_queue.make_mut().schedule(
        wheel,
        inverted,
        "out",
        "atie",
        0,
        crate::xspice::EventValue::Digital(crate::xspice::DigitalValue::zero()),
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(0.0)),
        Some((Some("Verilog-A/AMS instance 'xtick'".to_string()), wheel)),
        "HDL events run before the code models' wave at one instant"
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(0.0)),
        bound(&circuit, 0.0)
    );

    // A code-model event before it: the code model owns the point, and is
    // named as a code model rather than as a Verilog-A module.
    let earlier = wheel / 2.0;
    circuit.scheduler.xspice_event_queue.make_mut().schedule(
        earlier,
        inverted,
        "out",
        "aring",
        0,
        crate::xspice::EventValue::Digital(crate::xspice::DigitalValue::one()),
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(0.0)),
        Some((
            Some("XSPICE code-model instance 'aring'".to_string()),
            earlier
        )),
        "the earliest activation owns the point, and carries its own noun"
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(0.0)),
        bound(&circuit, 0.0)
    );

    // Each lane is filtered against the accepted point on its own. A queue
    // whose earliest event is at or before that point is not an activation
    // after it — and dropping out must not take the other lane's live one
    // with it, which is what a filter applied after the fold would do.
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(earlier)),
        Some((Some("Verilog-A/AMS instance 'xtick'".to_string()), wheel)),
        "a stale code-model event does not hide the wheel's activation"
    );
    assert_eq!(
        folded(&circuit, ActivationLanes::scheduled(earlier)),
        bound(&circuit, earlier)
    );

    // The landing question drops the wheel's lane when the stepper has no
    // legal interval to it, and only that lane: the coupled queue is landed
    // whatever the floor is.
    assert_eq!(
        folded(&circuit, ActivationLanes::landing(0.0, wheel * 4.0)),
        Some((
            Some("XSPICE code-model instance 'aring'".to_string()),
            earlier
        )),
        "the floor filter drops the wheel's lane and only the wheel's lane: a \
         coupled code model's event is landed whatever the floor is"
    );
}

/// An uncoupled code-model queue is not an activation, but is still a lane.
///
/// The two answers are different questions about the same queue: coupling is
/// what makes an event *landed*, and only a landed activation paces an
/// accepted point, while the runtime breakpoint list carries every queue's
/// next event whether or not anything lands on it.
#[test]
fn an_uncoupled_code_model_queue_is_a_breakpoint_lane_and_not_an_activation() {
    use crate::circuit::ActivationLanes;

    let mut circuit = crate::CircuitData::new();
    let node = circuit.get_or_create_node("out");
    circuit.scheduler.xspice_event_queue.make_mut().schedule(
        1.0e-12,
        node,
        "out",
        "aring",
        0,
        crate::xspice::EventValue::Digital(crate::xspice::DigitalValue::one()),
    );

    assert!(!circuit.has_coupled_event_nets());
    assert_eq!(
        circuit.next_xspice_activation().map(|a| a.seconds()),
        Some(1.0e-12),
        "the queue reaches the stepper through the breakpoint list"
    );
    assert_eq!(
        circuit
            .next_activation(ActivationLanes::scheduled(0.0))
            .expect("both lanes are readable")
            .map(|activation| activation.seconds()),
        None,
        "an uncoupled code-model event paces no accepted point"
    );
    assert_eq!(
        circuit
            .next_activation(ActivationLanes::landing(0.0, 0.0))
            .expect("both lanes are readable")
            .map(|activation| activation.seconds()),
        None,
        "and the stepper lands no point for one either"
    );
}

/// The analog step floor is one stored value that every lane reads.
///
/// Invariant 7 of the scheduler design: the coordinator, every mixed module
/// and the coupled code-model participant measure a stepped-past activation
/// against the *same* interval, or the two halves disagree about what "stepped
/// past an activation" means and a schedule the analog side merely cannot
/// resolve is reported as a lost breakpoint. There is one setter, it
/// normalizes once, and the copies the wheel and the modules hold are that one
/// value — including the normalization, which is what a second `if
/// floor > 0.0` written somewhere else would eventually get wrong.
///
/// `CircuitScheduler::analog_step_floor` is read back here as the participant
/// itself reads it: it is the expression
/// `XspiceDigitalParticipant::event_was_reachable` evaluates.
#[test]
fn the_analog_step_floor_is_one_stored_value_every_lane_reads() {
    let (mut circuit, _matrix, _solution, _resource) =
        fixture(crate::xspice::EvaluationPhase::CircuitTrial);
    assert_eq!(circuit.mixed_signal_hosts.len(), 2);

    for floor in [2.5e-12, 1.0e-9, 0.0, -1.0e-12, f64::NAN, f64::INFINITY] {
        circuit.set_analog_step_floor(floor);
        let stored = circuit.scheduler.analog_step_floor();
        let expected = if floor.is_finite() && floor > 0.0 {
            floor
        } else {
            0.0
        };
        assert_eq!(
            stored, expected,
            "a request of {floor:e} is normalized once, to {expected:e}"
        );
        assert_eq!(
            circuit
                .scheduler
                .mixed_digital_coordinator
                .as_ref()
                .expect("the fixture enrolls its modules")
                .analog_step_floor(),
            stored,
            "the wheel measures against the circuit's one floor"
        );
        for host in &circuit.mixed_signal_hosts {
            assert_eq!(
                host.analog_step_floor(),
                stored,
                "every module measures against the circuit's one floor"
            );
        }
    }
}

/// One mixed instance with a plain electrical A/D bridge and nothing the
/// discrete half feeds back into.
///
/// Deliberately *not* the coupled fixture above: every bridge there sits on an
/// event net, so the electrical bridge tables are empty after enrollment and
/// there is no threshold crossing for a settle to date. This one has exactly
/// one crossing to date, no D/A output and no discrete read, so the causal
/// latch never arms and two settles of the same candidate are comparable.
fn sampler_fixture() -> (crate::CircuitData, Vec<f64>) {
    let engine = crate::Engine::new(crate::SimulationConfig::default());
    let deck = crate::Netlist::parse("one sampler\nRa a 0 1k\n.end\n").unwrap();
    let mut circuit = engine.build_circuit(&deck).unwrap();
    let a = circuit.get_node_by_name("a").unwrap();
    let mut host = compile_unstarted(
        r#"
module sampler(a,sense);
 inout a; electrical a;
 input sense; wire sense;
 reg seen; initial seen=0;
 always @(sense) seen=sense;
 analog I(a) <+ V(a)*1e-6;
endmodule
"#,
        None,
        "xsample",
        &[a],
        SchedulerLimits::default(),
    )
    .unwrap();
    host.add_adc_bridge("sense", 0, (a, 0), 0.4, 0.6).unwrap();
    circuit.add_mixed_signal_host(host).unwrap();
    circuit
        .finalize_mixed_digital(
            &std::collections::BTreeSet::new(),
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    circuit.begin_veriloga_analysis(2).unwrap();
    circuit.start_mixed_digital_execution().unwrap();
    let size = circuit.matrix_size();
    let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
    let matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries).unwrap();
    circuit.link_indices(&matrix);
    let solution = vec![0.0; size];
    (circuit, solution)
}

fn backward_euler() -> crate::numerics::integration::CompanionCoefficients {
    crate::numerics::integration::CompanionCoefficients::backward_euler()
}

/// A probe, an inspection and an acceptance of the same candidate settle the
/// same way.
///
/// The four trial kinds are four callers of one settle body, and the only
/// things that separate them are whether the trial may ever commit, whether it
/// owns the code-model rollback image, and which evaluation phase the code
/// models see. None of those is allowed to reach the boundary: a crossing the
/// Newton probe interpolated at one instant, published into one tick, must be
/// the same crossing at the same instant in the same tick when the converged
/// candidate is inspected and again when the timepoint is accepted — otherwise
/// the engine chases a root the acceptance then dates somewhere else.
///
/// Asserted on a candidate nothing feeds back into, so the causal latch stays
/// disarmed and the three settles really are asking the same question. R2.22's
/// carried case is the deliberate exception to this equality and has its own
/// pins.
#[test]
fn a_probe_an_inspection_and_an_acceptance_publish_one_settle() {
    let (mut circuit, mut solution) = sampler_fixture();
    let node = circuit.get_node_by_name("a").unwrap() - 1;

    // Accept t = 0 at 0 V so the bridge has a far end to interpolate from.
    let mut projected = Vec::new();
    circuit
        .accept_mixed_transient_with(
            &crate::abort_signal::NoAbort,
            0.0,
            0.0,
            &mut solution,
            XspiceCompanionPolicy {
                coefficients: &backward_euler(),
                xyce_one_step_order2: false,
            },
            true,
            false,
            None,
            false,
            &mut projected,
            |_, _, _, _| Ok::<(), SimulationError>(()),
        )
        .expect("the origin is accepted");

    solution[node] = 1.0;
    let settle = |circuit: &mut crate::CircuitData, kind| {
        let mut trial = circuit
            .open_trial(
                Candidate {
                    time: 1.0e-9,
                    dt: 1.0e-9,
                    analysis_step: Some((false, false)),
                },
                kind,
                XspiceCompanionPolicy {
                    coefficients: &backward_euler(),
                    xyce_one_step_order2: false,
                },
                None,
            )
            .expect("the candidate opens on every kind");
        trial
            .settle(&crate::abort_signal::NoAbort, &solution)
            .expect("the boundary settles");
        let record = trial.settle_record();
        // Dropped rather than committed, on every kind including the
        // acceptance: what is compared is the settle, not the promotion.
        drop(trial);
        record
    };

    let probe = settle(&mut circuit, TrialKind::Probe);
    let [(moved, crossing)] = probe.1[0][..] else {
        panic!("the instance has exactly one A/D bridge: {:?}", probe.1)
    };
    let crossing = crossing.expect("the bridge crossed inside this step");
    assert!(
        moved && crossing > 0.0 && crossing < 1.0e-9,
        "the rise crosses the 0.6 V threshold strictly inside the step: {crossing:e}"
    );
    assert_eq!(
        settle(&mut circuit, TrialKind::Inspection),
        probe,
        "the inspection of the converged candidate publishes the probe's crossings"
    );
    assert_eq!(
        settle(&mut circuit, TrialKind::Acceptance),
        probe,
        "the accepted timepoint publishes the probe's crossings"
    );
}

/// A trial that can never commit is refused a reservation, by name.
///
/// `prepare` is the acceptance barrier's validate-all half, and what makes it
/// safe is that nothing before `commit` promotes anything. A probe or an
/// inspection has no promotion to reserve — a probe exists so a residual can be
/// assembled at a timepoint the solver is not committing, and an inspection
/// exists so the engine can read a root it will then land on with a fresh
/// trial — so asking for one is a protocol error and is reported as one rather
/// than quietly promoting a speculative candidate.
#[test]
fn only_an_acceptance_trial_may_be_prepared_for_commit() {
    let (mut circuit, solution) = sampler_fixture();
    for (kind, expected) in [
        (TrialKind::Probe, "numerical probe"),
        (TrialKind::Inspection, "candidate inspection"),
        (TrialKind::OperatingPoint, "operating-point"),
    ] {
        let mut trial = circuit
            .open_trial(
                Candidate {
                    time: 0.0,
                    dt: 0.0,
                    analysis_step: Some((true, false)),
                },
                kind,
                XspiceCompanionPolicy {
                    coefficients: &backward_euler(),
                    xyce_one_step_order2: false,
                },
                None,
            )
            .expect("the candidate opens");
        trial
            .settle(&crate::abort_signal::NoAbort, &solution)
            .expect("the boundary settles");
        let refusal = trial
            .prepare()
            .err()
            .expect("a trial that cannot commit is refused a reservation")
            .to_string();
        assert!(
            refusal.contains(expected) && refusal.contains("cannot be prepared for acceptance"),
            "{kind:?} is refused by naming what it is for: {refusal}"
        );
    }
}

/// The candidate ledger outlives the probe that armed it, and belongs to the
/// candidate rather than to the run.
///
/// The engine's re-solve is not a later pass of one trial: a write that lands
/// in Newton probe *k* is rolled back before probe *k+1* opens, while its
/// effect — the analog solution it moved — is precisely what probe *k+1*
/// solves. So the fact that this candidate was fed back into has to survive the
/// rollback, or the crossing that write caused is interpolated into the
/// interval instead of dated at the endpoint and the controller bisects into a
/// root it has already landed on. That is the mechanism that makes the
/// two-instance form, `a_crossing_carried_between_two_instances_is_landed_on_once`,
/// land once.
///
/// Where it survives is the scheduler: the instances are moved out of the
/// circuit for the life of a trial and their ledgers are lent to them for
/// exactly that long, so between trials the live copy is the parked one and a
/// rolled-back probe cannot reach it. The keying is the candidate's own
/// timestamp, so a candidate at another time carries nothing, and an acceptance
/// clears it — a new accepted point is a new interval.
#[test]
fn the_candidate_ledger_survives_a_rolled_back_probe() {
    let (mut circuit, mut matrix, mut solution, _resource) =
        fixture(crate::xspice::EvaluationPhase::CircuitTrial);
    let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;

    assert!(
        circuit
            .scheduler
            .ledgers
            .iter()
            .all(|ledger| ledger.carried_candidate().is_none()),
        "nothing is latched before the first trial"
    );

    // The rising trigger runs the controller's process, which writes the
    // discrete `sampled` its own analog block reads: the candidate has been fed
    // back into.
    solution[stimulus] = 1.0;
    stamp(&mut circuit, &mut matrix, &solution).unwrap();
    assert!(
        circuit
            .scheduler
            .ledgers
            .iter()
            .any(|ledger| ledger.carried_candidate() == Some(0.0)),
        "the probe that was rolled back left its candidate latched on the scheduler"
    );
    assert!(
        circuit.scheduler.ledgers[0].carries_at(0.0, 0),
        "a crossing found on this candidate is carried by the write"
    );
    assert!(
        !circuit.scheduler.ledgers[0].carries_at(1.0e-9, 0),
        "a candidate at another time carries nothing"
    );

    // A second Newton probe of the same candidate still sees the latch: this
    // is the probe whose crossing would otherwise be interpolated.
    stamp(&mut circuit, &mut matrix, &solution).unwrap();
    assert_eq!(
        circuit.scheduler.ledgers[0].carried_candidate(),
        Some(0.0),
        "arming is once per candidate, not once per probe"
    );

    // Acceptance is the other half of the keying rule, and it needs a fixture
    // whose code models expect the accepted phase. A refused acceptance is
    // rolled back like a probe and leaves the latch standing; the one that
    // commits clears it.
    let (mut accepting, _, mut solution, _) = fixture(crate::xspice::EvaluationPhase::AcceptedStep);
    let stimulus = accepting.get_node_by_name("stimulus").unwrap() - 1;
    solution[stimulus] = 1.0;
    for refuse in [true, false] {
        let rollback = accepting.capture_xspice_acceptance();
        let mut projected = Vec::new();
        let result = accepting.accept_mixed_transient_with(
            &crate::abort_signal::NoAbort,
            0.0,
            0.0,
            &mut solution,
            XspiceCompanionPolicy {
                coefficients: &backward_euler(),
                xyce_one_step_order2: false,
            },
            true,
            false,
            Some(rollback.resources()),
            false,
            &mut projected,
            |_, _, _, _| {
                if refuse {
                    Err(SimulationError::Circuit("injected refusal".into()))
                } else {
                    Ok(())
                }
            },
        );
        if refuse {
            result.expect_err("the injected refusal ends this acceptance");
            for (index, value) in projected.into_iter().rev() {
                solution[index] = value;
            }
            accepting.restore_xspice_acceptance(rollback).unwrap();
            assert!(
                accepting
                    .scheduler
                    .ledgers
                    .iter()
                    .any(|ledger| ledger.carried_candidate() == Some(0.0)),
                "a refused acceptance is rolled back like a probe and the latch stands"
            );
        } else {
            result.expect("the retry is accepted");
            accepting.commit_xspice_acceptance(rollback);
            assert!(
                accepting
                    .scheduler
                    .ledgers
                    .iter()
                    .all(|ledger| ledger.carried_candidate().is_none()),
                "a new accepted point is a new interval and the latch is cleared"
            );
        }
    }
}

/// A new analysis forgets the parked candidate ledger, and a checkpoint cannot
/// smuggle a stale one back in.
///
/// The instances clear their own ledgers at analysis start, and before the
/// ledger was parked on the scheduler that was the whole of it. It is not any
/// more: between trials an enrolled instance holds a place-holder and the facts
/// sit in [`crate::circuit::scheduler::CircuitScheduler`]'s vector, so a `clear`
/// that reaches only the instance clears nothing that matters. The failure that
/// leaves is silent and wrong in the worst direction — an `.op` followed by a
/// `.tran`, or the next point of a sweep, opens a trial at a candidate time the
/// previous analysis still keys, and the first crossings of the new run are
/// dated at the trial endpoint on the strength of a write from a run that is
/// over, so the engine asks for no interior root where there is one.
///
/// The second half of the title is the reason there is one call site to fix
/// rather than two: a mixed checkpoint of an enrolled instance is refused by
/// name, so no restore can install a ledger from another run either.
#[test]
fn a_parked_ledger_is_forgotten_at_analysis_restart_and_checkpoint_restore() {
    let (mut circuit, mut matrix, mut solution, _resource) =
        fixture(crate::xspice::EvaluationPhase::CircuitTrial);
    let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;
    solution[stimulus] = 1.0;

    let arm = |circuit: &mut crate::CircuitData, matrix: &mut crate::solver::StaticMatrix| {
        stamp(circuit, matrix, &solution).unwrap();
        assert!(
            circuit
                .scheduler
                .ledgers
                .iter()
                .any(|ledger| ledger.carried_candidate() == Some(0.0)),
            "the probe that was rolled back left its candidate latched on the scheduler"
        );
    };

    arm(&mut circuit, &mut matrix);
    circuit
        .begin_veriloga_analysis(2)
        .expect("a fresh transient analysis starts");
    assert!(
        circuit
            .scheduler
            .ledgers
            .iter()
            .all(|ledger| ledger.carried_candidate().is_none()),
        "a new analysis forgets every parked ledger, not the place-holders the \
         instances are holding between trials"
    );

    // The fresh analysis handed the coordinator a fresh wheel, which has to be
    // started before a second trial can open on it — the same order the
    // fixture's own setup uses.
    circuit
        .start_mixed_digital_execution()
        .expect("the new analysis's wheel starts");
    arm(&mut circuit, &mut matrix);
    let refusal = circuit.mixed_signal_hosts[0]
        .checkpoint()
        .err()
        .expect("an enrolled instance has no checkpoint of its own")
        .to_string();
    assert!(
        refusal.contains("a circuit-owned digital domain requires a circuit checkpoint"),
        "the restore path cannot reinstall another run's ledger because it \
         cannot reach an enrolled instance at all: {refusal}"
    );
    circuit
        .begin_veriloga_analysis(2)
        .expect("a second fresh analysis starts");
    assert!(
        circuit
            .scheduler
            .ledgers
            .iter()
            .all(|ledger| ledger.carried_candidate().is_none()),
        "and the forgetting is the bracket's, so it repeats"
    );
}

#[test]
fn absdelta_interval_limits_and_cancellation_restore_every_trial_kind() {
    use crate::abort_signal::{CountingAbort, NoAbort};
    let engine = crate::Engine::default();
    let deck = crate::Netlist::parse("interval observer\nRa a 0 1k\n.end\n").unwrap();
    let mut baseline = engine.build_circuit(&deck).unwrap();
    let a = baseline.get_node_by_name("a").unwrap();
    let host = compile_unstarted(
        r#"
`timescale 1ps/1ps
module observer(a);
 input a; electrical a;
 integer first=0, second=0;
 always @(absdelta(V(a),0.015625,1p)) first=first+1;
 always @(absdelta(V(a),0.015625,1p)) second=second+1;
endmodule
"#,
        None,
        "observer",
        &[a],
        SchedulerLimits {
            max_events_per_tick: 32,
            ..Default::default()
        },
    )
    .unwrap();
    baseline.add_mixed_signal_host(host).unwrap();
    baseline
        .finalize_mixed_digital(&Default::default(), &rspice_veriloga::NoPipelineControl)
        .unwrap();
    baseline.begin_veriloga_analysis(2).unwrap();
    baseline.start_mixed_digital_execution().unwrap();
    let size = baseline.matrix_size();
    let entries: Vec<_> = (0..size).map(|i| (i, i, 1.0)).collect();
    let matrix = crate::solver::StaticMatrix::from_triplets(size, size, &entries).unwrap();
    baseline.link_indices(&matrix);
    let mut solution = vec![0.0; size];
    baseline
        .accept_mixed_transient_with(
            &NoAbort,
            0.0,
            0.0,
            &mut solution,
            XspiceCompanionPolicy {
                coefficients: &backward_euler(),
                xyce_one_step_order2: false,
            },
            true,
            false,
            None,
            false,
            &mut Vec::new(),
            |_, _, _, _| Ok(()),
        )
        .unwrap();
    let count = |host: &MixedSignalHost, name| {
        u32::from_str_radix(&host.read_digital(name).unwrap(), 2).unwrap()
    };
    assert_eq!(count(&baseline.mixed_signal_hosts[0], "first"), 1);
    assert_eq!(count(&baseline.mixed_signal_hosts[0], "second"), 1);
    solution[a - 1] = 1.0;
    for kind in [
        TrialKind::Probe,
        TrialKind::Inspection,
        TrialKind::Acceptance,
    ] {
        let mut circuit = baseline.clone();
        for cancelled in [true, false] {
            circuit
                .scheduler
                .mixed_digital_coordinator
                .as_mut()
                .unwrap()
                .set_interval_event_limit(80);
            let abort = CountingAbort::new(4);
            let mut trial = circuit
                .open_trial(
                    Candidate {
                        time: 1e-9,
                        dt: 1e-9,
                        analysis_step: Some((false, false)),
                    },
                    kind,
                    XspiceCompanionPolicy {
                        coefficients: &backward_euler(),
                        xyce_one_step_order2: false,
                    },
                    None,
                )
                .unwrap();
            let error = trial
                .settle(if cancelled { &abort } else { &NoAbort }, &solution)
                .unwrap_err();
            if cancelled {
                assert!(matches!(error, SimulationError::Aborted), "{error}");
                assert_eq!(abort.count(), 5);
                assert_eq!(abort.polls_after_abort(), 0);
            } else {
                assert!(
                    matches!(error, SimulationError::ResourceLimit(error)
                    if error.resource == crate::ResourceKind::MixedIntervalEvents
                        && error.limit == 80 && error.requested == 82),
                    "{error}"
                );
            }
            assert!(
                count(&trial.hosts_mut()[0], "first") > 1,
                "refusal occurs after speculative execution"
            );
            drop(trial);
            assert_eq!(count(&circuit.mixed_signal_hosts[0], "first"), 1);
            assert_eq!(count(&circuit.mixed_signal_hosts[0], "second"), 1);
        }
        circuit
            .scheduler
            .mixed_digital_coordinator
            .as_mut()
            .unwrap()
            .set_interval_event_limit(128);
        let mut retry = circuit
            .open_trial(
                Candidate {
                    time: 1e-9,
                    dt: 1e-9,
                    analysis_step: Some((false, false)),
                },
                kind,
                XspiceCompanionPolicy {
                    coefficients: &backward_euler(),
                    xyce_one_step_order2: false,
                },
                None,
            )
            .unwrap();
        retry.settle(&NoAbort, &solution).unwrap();
        assert_eq!(count(&retry.hosts_mut()[0], "first"), 65);
        assert_eq!(count(&retry.hosts_mut()[0], "second"), 65);
        retry.settle(&NoAbort, &solution).unwrap();
        assert_eq!(
            count(&retry.hosts_mut()[0], "first"),
            65,
            "settlement does not replay the interval"
        );
        if kind == TrialKind::Acceptance {
            retry.prepare().unwrap().commit();
        }
        drop(retry);
        let expected = if kind == TrialKind::Acceptance { 65 } else { 1 };
        assert_eq!(count(&circuit.mixed_signal_hosts[0], "first"), expected);
        assert_eq!(count(&circuit.mixed_signal_hosts[0], "second"), expected);
    }
}

fn probe_at(
    circuit: &mut crate::CircuitData,
    matrix: &mut crate::solver::StaticMatrix,
    solution: &[f64],
    companion: XspiceCompanionPolicy<'_>,
    time: f64,
    dt: f64,
) {
    matrix.values_mut().fill(0.0);
    let mut rhs = vec![0.0; solution.len()];
    circuit
        .stamp_mixed_transient_trial(
            &crate::abort_signal::NoAbort,
            matrix,
            &mut rhs,
            time,
            dt,
            solution,
            companion,
            true,
            false,
        )
        .unwrap();
}

fn inspect_at(
    circuit: &mut crate::CircuitData,
    solution: &[f64],
    companion: XspiceCompanionPolicy<'_>,
    (time, dt, minimum_timestep): (f64, f64, f64),
    recorded: Option<MixedInspectionRecord>,
) -> MixedCandidateInspection {
    circuit
        .visit_mixed_transient_candidate_task(
            &crate::abort_signal::NoAbort,
            time,
            dt,
            solution,
            companion,
            minimum_timestep,
            true,
            false,
            rspice_veriloga_runtime::AnalogTaskKind::Finish,
            false,
            &mut |_| unreachable!("this fixture's module runs no analog task"),
            recorded,
        )
        .unwrap()
}

/// The candidate inspection takes what the residual proof's probe trial read
/// off its own settle of the same candidate, and only that.
///
/// A probe trial records only when asked, and taking the record ends the
/// request. The record answers only the candidate, companion, minimum
/// timestep, converter step and solution it was settled from, bit for bit;
/// anything else is settled afresh. What it recorded is what a fresh
/// inspection of the candidate finds, whichever bit the A/D bridge reads
/// (debug builds also check that on every inspection that takes a record,
/// which is what covers the interior-root answer: this fixture's first point
/// has no interval to hold one).
#[test]
fn a_probe_trial_records_what_the_candidate_inspection_finds_there() {
    let (mut circuit, mut matrix, mut solution, _) =
        fixture(crate::xspice::EvaluationPhase::CircuitTrial);
    let stimulus = circuit.get_node_by_name("stimulus").unwrap() - 1;
    let coeff = crate::numerics::integration::CompanionCoefficients::backward_euler();
    let companion = XspiceCompanionPolicy {
        coefficients: &coeff,
        xyce_one_step_order2: false,
    };
    let point @ (time, dt, minimum_timestep) = (0.0, 0.0, 1e-18);
    let candidate = Candidate {
        time,
        dt,
        analysis_step: Some((true, false)),
    };
    for level in [0.0, 1.0] {
        solution[stimulus] = level;
        probe_at(&mut circuit, &mut matrix, &solution, companion, time, dt);
        assert!(circuit.take_mixed_inspection_record().is_none());
        circuit.request_mixed_inspection_record(minimum_timestep);
        probe_at(&mut circuit, &mut matrix, &solution, companion, time, dt);
        let record = circuit
            .take_mixed_inspection_record()
            .expect("an asked probe trial with nothing to deliver records its candidate");
        probe_at(&mut circuit, &mut matrix, &solution, companion, time, dt);
        assert!(circuit.take_mixed_inspection_record().is_none());

        let settled = inspect_at(&mut circuit, &solution, companion, point, None);
        eprintln!(
            "stimulus {level}: recorded {:?}, settled {settled:?}",
            record.inspection
        );
        assert_eq!(record.inspection, settled);
        assert_eq!(
            inspect_at(
                &mut circuit,
                &solution,
                companion,
                point,
                Some(record.clone())
            ),
            settled
        );

        let key = InspectionKey::of(
            candidate,
            companion,
            minimum_timestep,
            circuit.boundary_converter_stepped_at_accepted_point(),
        )
        .unwrap();
        assert!(record.answers(key, &solution));
        for moved in [f64::from_bits(level.to_bits() + 1), -level] {
            let mut other = solution.clone();
            other[stimulus] = moved;
            assert!(!record.answers(key, &other), "{level} answered {moved}");
        }
        for other in [
            InspectionKey {
                time: 1e-9_f64.to_bits(),
                ..key
            },
            InspectionKey {
                dt: 1e-9_f64.to_bits(),
                ..key
            },
            InspectionKey {
                analysis_step: (false, false),
                ..key
            },
            InspectionKey {
                companion: [0; 4],
                ..key
            },
            InspectionKey {
                xyce_one_step_order2: true,
                ..key
            },
            InspectionKey {
                minimum_timestep: (2.0 * minimum_timestep).to_bits(),
                ..key
            },
            InspectionKey {
                converter_stepped: !key.converter_stepped,
                ..key
            },
        ] {
            assert!(
                !record.answers(other, &solution),
                "{other:?} answered {key:?}"
            );
        }
    }
}
