//! A run keeps the stimuli its sources read, and is held to them: the record
//! names each and its fingerprint, the design it ran is digested with them,
//! and a waiting run expires for an edit to a stimulus it reads and for no
//! other.

use super::fixtures::runnable_state;
use super::*;
use crate::simulation::controller::test_host::RunTestHost;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::stimulus_library::definition::{StimulusDefinition, StimulusId};
use rspice_results::run_setup::RunStimulus;

/// The divider with its drive `V1` following `vin_step`, a pulse, beside
/// `vin_chirp`, a sine no source reads; with both ids and V1's component id.
fn divider_with_stimuli() -> (RunTestHost, StimulusId, StimulusId, u64) {
    let mut state = runnable_state();
    let mut step = StimulusDefinition::new("vin_step", ComponentType::VoltageSourcePulse, || 1)
        .expect("a stimulus");
    step.params = "v1=0 v2=1 td=0 tr=1n tf=1n pw=1u per=2u".to_owned();
    let mut chirp = StimulusDefinition::new("vin_chirp", ComponentType::VoltageSourceSin, || 1)
        .expect("a stimulus");
    chirp.params = "vo=0 va=1 freq=1k".to_owned();
    let ids = (step.id(), chirp.id());
    let drive = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| ComponentType::VoltageSource == component.kind)
        .expect("the divider's drive");
    step.use_on(drive).expect("the drive follows the step");
    let drive = drive.id;
    let library = &mut state.model.workspace.content.stimulus_library;
    library.insert(step).expect("a fresh name");
    library.insert(chirp).expect("a fresh name");
    (state, ids.0, ids.1, drive)
}

fn stimulus(state: &RunTestHost, id: StimulusId) -> &StimulusDefinition {
    state
        .model
        .workspace
        .content
        .stimulus_library
        .get(id)
        .expect("the stimulus")
}

fn kept_stimuli(state: &RunTestHost) -> Vec<RunStimulus> {
    SimulationController::build_prepared_snapshot(state, SimulationRunIntent::SimulateRunSet)
        .expect("the run prepares")
        .setup()
        .expect("the run keeps its setup")
        .stimuli
        .clone()
}

/// The run's record names the stimulus each source read, its id and the
/// fingerprint of what it drove, and whether the test or the drawing chose
/// it; the design it ran is digested with them.
#[test]
fn a_run_record_names_each_stimulus_and_its_fingerprint() {
    let (mut state, step, chirp, drive) = divider_with_stimuli();
    let name = |state: &RunTestHost| {
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == drive)
            .map(|component| format!("/{}", component.name))
            .expect("the drive")
    };
    assert_eq!(
        kept_stimuli(&state),
        [RunStimulus {
            source: name(&state),
            stimulus: "vin_step".to_owned(),
            id: step.as_uuid(),
            fingerprint: stimulus(&state, step).fingerprint(),
            chosen: false,
        }]
    );

    state
        .model
        .choose_test_stimulus(drive, chirp)
        .expect("the test chooses the chirp");
    let snapshot =
        SimulationController::build_prepared_snapshot(&state, SimulationRunIntent::SimulateRunSet)
            .expect("the run prepares");
    let kept = snapshot.setup().expect("the run keeps its setup");
    assert_eq!(
        kept.stimuli,
        [RunStimulus {
            source: name(&state),
            stimulus: "vin_chirp".to_owned(),
            id: chirp.as_uuid(),
            fingerprint: stimulus(&state, chirp).fingerprint(),
            chosen: true,
        }]
    );
    assert!(
        snapshot
            .executable_netlist()
            .contains("is driven by stimulus vin_chirp, this test's choice"),
        "{}",
        snapshot.executable_netlist()
    );
    let drawing_alone = state
        .model
        .plan_inspect_design_projection()
        .expect("the divider projects")
        .design_digest();
    assert!(kept.design.is_some());
    assert_ne!(kept.design, drawing_alone, "the stimuli are folded in");
    assert_eq!(kept.design, state.model.test_design_digest());

    // An edit to the stimulus the run read is a change of the design it ran.
    state
        .model
        .workspace
        .content
        .stimulus_library
        .get_mut(chirp)
        .expect("the chirp")
        .params = "vo=0 va=2 freq=1k".to_owned();
    assert_ne!(kept.design, state.model.test_design_digest());
}

/// A run waiting to be dispatched is not expired by an edit to a stimulus
/// none of its sources reads, and is by an edit to the one they do.
#[test]
fn a_waiting_run_expires_only_for_a_stimulus_it_reads() {
    let (mut state, step, chirp, _) = divider_with_stimuli();
    let mut controller = SimulationController::new();
    controller.preflight_run_set(&state).expect("preflight");
    state
        .model
        .workspace
        .content
        .stimulus_library
        .get_mut(chirp)
        .expect("the chirp")
        .params = "vo=0 va=2 freq=1k".to_owned();
    controller
        .consume_snapshot_for_dispatch(&state)
        .expect("an edit to a stimulus no source reads leaves the run as checked");

    controller.preflight_run_set(&state).expect("preflight");
    state
        .model
        .workspace
        .content
        .stimulus_library
        .get_mut(step)
        .expect("the step")
        .params = "v1=0 v2=2 td=0 tr=1n tf=1n pw=1u per=2u".to_owned();
    let error = controller
        .consume_snapshot_for_dispatch(&state)
        .expect_err("an edit to the stimulus the drive reads expires the run");
    assert_eq!(
        error.message(),
        format!(
            "{} · a stimulus the run reads changed",
            crate::simulation::controller::run_inputs::DESIGN_CHANGED_SINCE_CHECK
        )
    );
}
