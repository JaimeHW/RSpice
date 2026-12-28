//! A transient's accuracy preset reaches its deck as the three bounds it
//! names, a bound the analysis states itself keeps its value, and the
//! presets order a stiff circuit's step count.

use crate::simulation::controller::test_execution::run_generated_batch_in;
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::{AnalysisDraft, AnalysisKind, NumericOverrideOption};
use crate::state::{AnalysisType, ComponentType, Point, SimulationRun};
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::accuracy::TransientAccuracy;
use rspice_simulation_contract::drafts::TranSetup;

/// Place `kind` holding `value`, each terminal wired out to a label naming
/// its node.
pub(super) fn place(state: &mut RunTestHost, kind: ComponentType, value: &str, nodes: &[&str]) {
    let at = Point::new(
        100 + 200 * state.model.schematic.document().components.len() as i32,
        100,
    );
    let id = state.model.schematic.add_component(kind, at);
    let component = state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == id)
        .expect("the placed part");
    component.value = value.to_owned();
    let terminals = rspice_design::schematic::component_edit::legacy_terminal_points(component);
    assert_eq!(terminals.len(), nodes.len());
    for (terminal, node) in terminals.into_iter().zip(nodes) {
        let end = Point::new(terminal.x, terminal.y + 20);
        state.model.schematic.add_wire(vec![terminal, end]).unwrap();
        state.model.schematic.add_net_label(end, (*node).to_owned());
    }
}

/// A host with no analysis enabled and no run-set axes.
pub(super) fn empty_test() -> RunTestHost {
    let mut state = RunTestHost::default();
    state.model.sim_setup.run_set =
        rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
    for id in plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>()
    {
        plan.set_enabled(id, false).unwrap();
    }
    state
}

/// Add `draft` to the test's plan, with `record` as its numeric options.
pub(super) fn add(
    state: &mut RunTestHost,
    draft: AnalysisDraft,
    record: Option<rspice_simulation_contract::numeric_override::AnalysisNumericOverride>,
) -> crate::product::AnalysisInstanceId {
    let plan = state.model.sim_setup.analysis_plan.as_mut().unwrap();
    let (id, _) = plan.insert(draft.kind()).unwrap();
    plan.edit(id, move |slot| *slot = draft).unwrap();
    if let Some(record) = record {
        plan.set_numeric_override(id, Some(record)).unwrap();
    }
    id
}

/// A 1 ns pulse edge into a 1 ns RC section loaded by a 1 ms one: the fast
/// node forces short steps at every edge and the slow one long settling.
fn stiff_ladder() -> RunTestHost {
    let mut state = empty_test();
    place(
        &mut state,
        ComponentType::VoltageSource,
        "PULSE(0 1 0 1n 1n 4u 10u)",
        &["in", "0"],
    );
    place(&mut state, ComponentType::Resistor, "1k", &["in", "a"]);
    place(&mut state, ComponentType::Capacitor, "1p", &["a", "0"]);
    place(&mut state, ComponentType::Resistor, "1meg", &["a", "out"]);
    place(&mut state, ComponentType::Capacitor, "1n", &["out", "0"]);
    place(&mut state, ComponentType::Ground, "", &["0"]);
    state
}

fn transient(accuracy: Option<TransientAccuracy>, max_step: &str) -> AnalysisDraft {
    AnalysisDraft::Transient(TranSetup {
        stop: "20u".into(),
        step: "10n".into(),
        start: "0".into(),
        max_step: max_step.into(),
        accuracy,
        ..TranSetup::default()
    })
}

/// The transient's executed deck, as the engine reads it.
fn deck(state: &RunTestHost, run: &SimulationRun) -> rspice_core::Netlist {
    let decks = &state.model.simulation.retained.executed_decks;
    let point = decks
        .get(run.id)
        .and_then(|deck| deck.point(0))
        .expect("the run keeps the transient's deck");
    rspice_core::Netlist::parse(&point.deck.text()).expect("the executed deck reads")
}

fn steps(run: &SimulationRun) -> usize {
    let transient = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == AnalysisType::Transient)
        .expect("a transient result");
    transient
        .waveforms
        .iter()
        .find(|waveform| waveform.name.eq_ignore_ascii_case("V(a)"))
        .expect("V(a)")
        .x
        .read_whole()
        .unwrap()
        .len()
}

fn tran_max_step(netlist: &rspice_core::Netlist) -> Option<f64> {
    netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            rspice_core::netlist::AnalysisCommand::Tran { max_step, .. } => Some(*max_step),
            _ => None,
        })?
}

/// A test that keeps a transient's points within a tolerance keeps fewer of
/// them, whether the transient runs once or at each point of a run set.
#[test]
fn points_kept_within_a_tolerance_thin_a_transient_and_each_of_its_points() {
    use rspice_simulation_contract::output_policy::KeptPoints;
    use rspice_simulation_contract::run_set::{RunSetDimension, RunSetDimensionKind};

    let run = |kept: KeptPoints, temperatures: &[&str]| {
        let mut state = stiff_ladder();
        add(&mut state, transient(None, "1u"), None);
        state.model.sim_setup.save_policy.kept_points = kept;
        state.model.sim_setup.save_policy.absolute_tolerance = 1e-2;
        if !temperatures.is_empty() {
            state.model.sim_setup.run_set.dimensions = vec![RunSetDimension::new(
                "fixture-temperature",
                RunSetDimensionKind::Temperature,
                temperatures,
            )];
        }
        let run = run_generated_batch_in(&mut state, SimulationRunLifecycle::Completed);
        let points = run
            .analyses
            .iter()
            .filter(|analysis| !analysis.waveforms.is_empty())
            .count();
        assert_eq!(points, temperatures.len().max(1));
        steps(&run)
    };
    for temperatures in [&[][..], &["27", "85"][..]] {
        let whole = run(KeptPoints::EverySolved, temperatures);
        let thinned = run(KeptPoints::WithinTolerance, temperatures);
        assert!(
            thinned < whole / 2,
            "{thinned} of {whole} points at {temperatures:?}"
        );
    }
}

/// Run the ladder's transient under `accuracy` and read back its deck.
fn run_and_read(
    accuracy: Option<TransientAccuracy>,
    max_step: &str,
    record: Option<rspice_simulation_contract::numeric_override::AnalysisNumericOverride>,
) -> (SimulationRun, rspice_core::Netlist) {
    let mut state = stiff_ladder();
    add(&mut state, transient(accuracy, max_step), record);
    let run = run_generated_batch_in(&mut state, SimulationRunLifecycle::Completed);
    let netlist = deck(&state, &run);
    (run, netlist)
}

#[test]
fn each_preset_writes_its_three_bounds_and_orders_the_step_count() {
    let mut counts = Vec::new();
    for accuracy in TransientAccuracy::ALL {
        let (run, netlist) = run_and_read(Some(accuracy), "auto", None);
        assert_eq!(
            netlist.options.timeint_reltol,
            Some(accuracy.relative_tolerance()),
            "{accuracy:?}"
        );
        assert_eq!(
            netlist.options.trtol,
            Some(accuracy.lte_ratio()),
            "{accuracy:?}"
        );
        let ceiling = tran_max_step(&netlist).expect("a stated step ceiling");
        assert!(
            (ceiling / accuracy.step_ceiling(20e-6) - 1.0).abs() < 1e-12,
            "{accuracy:?}: {ceiling}"
        );
        counts.push((accuracy, steps(&run)));
    }
    let [(_, liberal), (_, moderate), (_, conservative)] = counts[..] else {
        unreachable!("three presets");
    };
    // Moderate is the engine's own tolerances and ceiling.
    let (run, _) = run_and_read(None, "auto", None);
    let without = steps(&run);
    assert!(
        liberal < moderate && moderate == without && moderate < conservative,
        "steps by preset: {counts:?}, without a preset {without}"
    );
}

#[test]
fn a_bound_the_analysis_states_keeps_its_value_under_a_preset() {
    let mut record =
        rspice_simulation_contract::numeric_override::AnalysisNumericOverride::default();
    record
        .set_for_instance(
            AnalysisKind::Transient,
            rspice_simulation_contract::numeric_override::SolverOwnership::NONE,
            NumericOverrideOption::LteReltol,
            "5e-5",
        )
        .unwrap();
    let (_, netlist) = run_and_read(Some(TransientAccuracy::Liberal), "100n", Some(record));
    assert_eq!(netlist.options.timeint_reltol, Some(5e-5));
    assert_eq!(
        netlist.options.trtol,
        Some(TransientAccuracy::Liberal.lte_ratio())
    );
    assert_eq!(tran_max_step(&netlist), Some(100e-9));
}

#[test]
fn without_a_preset_the_deck_states_no_truncation_bounds() {
    let (_, netlist) = run_and_read(None, "auto", None);
    assert_eq!(netlist.options.timeint_reltol, None);
    assert_eq!(tran_max_step(&netlist), None);
}
