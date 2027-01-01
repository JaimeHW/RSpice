//! What a grid and its From run… picker keep between frames.

use rspice_simulation_contract::options::{NodeVoltage, StartupKind};
use rspice_ui_kit::raster::HeadlessContext as _;

use super::*;
use crate::state::{AnalysisResult, AnalysisType, DcOpResult, OperatingPointValue, SimulationRun};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

/// The voltage divider, whose middle net is `out`.
fn divider() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut harness.model.schematic,
    );
    harness
}

fn row(net: &str) -> NodeVoltage {
    NodeVoltage {
        net: net.to_owned(),
        value: "1".to_owned(),
    }
}

/// A grid looks its rows up in the design once for each change of the test,
/// the design or the filter, and not on the frames between.
#[test]
fn the_rows_are_looked_up_once_until_the_test_the_design_or_the_filter_changes() {
    let mut harness = divider();
    harness.model.sim_setup.options.nodesets = vec![row("out"), row("nowhere")];
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let frame = |harness: &mut FeatureHarness<SimulateFeature>| {
        let nets = harness.model.simulation_occurrence_nets();
        let nets = nets.as_deref().map(Vec::as_slice);
        let variables = plan_variables(&harness.model);
        let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
            show(
                ui,
                &mut harness.cx(),
                StartupKind::NodeSet,
                nets,
                &variables,
            );
        });
        let grid = &harness.state.options.grids[slot(StartupKind::NodeSet)];
        Arc::clone(grid.resolved.as_ref().expect("the grid resolved its rows"))
    };
    let stale = |resolved: &Resolved| {
        resolved
            .stale
            .iter()
            .map(Option::is_some)
            .collect::<Vec<_>>()
    };

    let first = frame(&mut harness);
    assert_eq!(stale(&first), [false, true]);
    assert_eq!(first.shown, [0, 1]);
    assert!(Arc::ptr_eq(&first, &frame(&mut harness)), "nothing changed");

    harness.state.options.grids[slot(StartupKind::NodeSet)].filter = "WHERE".to_owned();
    assert_eq!(frame(&mut harness).shown, [1]);

    harness.model.sim_setup.options.nodesets.pop();
    let fewer = frame(&mut harness);
    assert_eq!((stale(&fewer), fewer.shown.len()), (vec![false], 0));

    harness
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .clear();
    assert_eq!(stale(&frame(&mut harness)), [true], "the net is gone");
}

/// The picker lists each kept run and its points by name, and lists them
/// again only when the kept runs change; the voltages are read for the one
/// point chosen.
#[test]
fn the_picker_lists_names_once_and_a_choice_reads_its_own_point() {
    let mut harness = divider();
    let point = |id: u64, out: f64| {
        let volts = [("V(OUT)", out), ("out", 9.0), ("0", 0.0), ("m1#drain", 2.0)];
        AnalysisResult::new(id, AnalysisType::DcOp, "OP").with_dc_op(DcOpResult {
            node_voltages: volts
                .map(|(name, value)| OperatingPointValue {
                    name: name.to_owned(),
                    value,
                    unit: "V".to_owned(),
                })
                .to_vec(),
            ..DcOpResult::default()
        })
    };
    let mut several = SimulationRun::new(1);
    several.add_analysis(AnalysisResult::new(1, AnalysisType::Ac, "AC"));
    several.add_analysis(point(2, 0.5));
    several.add_analysis(point(3, 0.75));
    harness.model.simulation.retained.runs = vec![several].into();

    let mut picker = from_run::Picker::at(egui::Pos2::ZERO);
    let listed = picker.sources(&harness.model);
    assert!(Arc::ptr_eq(&listed, &picker.sources(&harness.model)));
    let [run] = listed.as_slice() else {
        panic!("one run: {listed:?}");
    };
    let fill = {
        let nets = harness
            .model
            .simulation_occurrence_nets()
            .expect("the design has nets");
        run.choice(1)
            .expect("its second point")
            .fill(&harness.model, &StartupNets::new(&nets))
            .expect("the run is kept")
    };
    let name = harness.model.simulation.retained.runs[0].name();
    assert_eq!(fill.caption, format!("From {name}, point 2: 1 node"));
    assert_eq!(
        fill.rows,
        [NodeVoltage {
            net: "out".to_owned(),
            value: "0.75".to_owned()
        }]
    );

    let mut single = SimulationRun::new(2);
    single.add_analysis(point(1, 0.25));
    harness.model.simulation.retained.runs.insert(0, single);
    let again = picker.sources(&harness.model);
    assert_eq!(again.len(), 2, "a new run is listed");
}
