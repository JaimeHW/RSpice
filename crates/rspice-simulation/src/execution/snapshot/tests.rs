//! Tests for snapshot identity and authorization.
//!
//! A snapshot must name exactly the netlist and task graph it was taken from,
//! so the cases here concentrate on refusal: a digest that does not match its
//! task, and a PVT change that must produce a new identity.

mod engine_refusals;
mod identity;
mod monte_carlo;
mod named_corners;
mod transient_checkpoint;

use super::*;
use crate::execution_options::SpecExecutionOptions;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::config::AnalysisConfig;
use std::ffi::OsString;
use std::path::PathBuf;

fn task() -> QueuedAnalysis {
    QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::dc_op(),
        config: Some(AnalysisConfig::dc_op()),
        spec_options: SpecExecutionOptions::default(),
        analysis_line: ".op".to_owned(),
    }
}

fn configured_op_task(config: rspice_simulation_contract::config::OpConfig) -> QueuedAnalysis {
    QueuedAnalysis {
        numeric_override: None,
        spec: operating_point_spec(&config),
        config: Some(AnalysisConfig::DcOp(config)),
        spec_options: SpecExecutionOptions::default(),
        analysis_line: ".op".to_owned(),
    }
}

#[test]
fn pvt_selected_operating_point_controls_reach_each_worker_and_solve() {
    use crate::runner::worker_contract::{WorkerAnalysisConfig, WorkerCornerBaseMode};
    use crate::sweeps::CornerBaseMode;
    use rspice_simulation_contract::config::OpConfig;
    use rspice_simulation_contract::config::OpInitialGuess;
    use rspice_simulation_contract::config::OpNodeInitialization;
    let base = OpConfig {
        initial_guess: OpInitialGuess::UserNodeVoltages,
        node_initialization: OpNodeInitialization::ForceIcValues,
        ..Default::default()
    };
    for temperature in [false, true] {
        let mut input = parts();
        input.executable_netlist =
            "configured OP points\nVDD in 0 1\nR1 in out 1k\nR2 out 0 1k\n.ic V(out)=0.8\n.end\n"
                .into();
        let mut declaration = if temperature {
            temperature_task(vec![27.0, 125.0])
        } else {
            corner_task(
                vec![rspice_vocabulary::product::ProcessCorner::TT],
                vec![1.0],
                vec![27.0, 125.0],
                true,
            )
        };
        let mode = CornerBaseMode::ConfiguredOp(Box::new(base.clone()));
        let wire = WorkerCornerBaseMode::from(&mode);
        let restored: WorkerCornerBaseMode =
            serde_json::from_str(&serde_json::to_string(&wire).unwrap()).unwrap();
        if temperature {
            declaration.spec_options.temp.as_mut().unwrap().base_mode = restored.into();
        } else {
            declaration.spec_options.corner.as_mut().unwrap().base_mode = restored.into();
        }
        input.tasks = vec![prepared(
            "configured-pvt-op",
            "Configured OP study",
            declaration,
        )];
        let mut altered = parts();
        altered.executable_netlist = input.executable_netlist.clone();
        altered.tasks = input.tasks.clone();
        let snapshot = PreparedRunSnapshot::new(input).unwrap();
        let options = &mut altered.tasks[0].task.spec_options;
        let mode = options
            .temp
            .as_mut()
            .map(|contract| &mut contract.base_mode)
            .or_else(|| {
                options
                    .corner
                    .as_mut()
                    .map(|contract| &mut contract.base_mode)
            })
            .unwrap();
        let CornerBaseMode::ConfiguredOp(config) = mode else {
            unreachable!()
        };
        config.node_initialization = OpNodeInitialization::UseIcAndNodeset;
        altered.tasks[0].config_digest = altered.tasks[0].payload_digest();
        assert_ne!(
            snapshot.digest(),
            PreparedRunSnapshot::new(altered).unwrap().digest()
        );
        let points: Vec<_> = snapshot
            .tasks
            .iter()
            .filter(|task| task.declared_point.is_some())
            .collect();
        assert_eq!(points.len(), 2);
        for (index, task) in points.iter().enumerate() {
            let config = task.task.config.as_ref().unwrap();
            let wire = WorkerAnalysisConfig::from(config);
            let restored: WorkerAnalysisConfig =
                serde_json::from_value(serde_json::to_value(&wire).unwrap()).unwrap();
            let restored = AnalysisConfig::from(restored);
            let result = crate::engine_bridge::EngineBridge::new()
                .run(
                    &restored,
                    task.executable_netlist_override.as_ref().unwrap(),
                )
                .unwrap();
            let output_voltage = result.measurement("V(out)").unwrap();
            let crate::results::SimulationResult::DcOp(result) = result else {
                panic!("OP result")
            };
            assert!((output_voltage - 0.8).abs() < 1e-10);
            assert_eq!(result.configuration.initial_guess, base.initial_guess);
            assert_eq!(
                result.configuration.node_initialization,
                base.node_initialization
            );
            assert_eq!(
                result.configuration.temperature_celsius,
                [27.0, 125.0][index]
            );
            assert_eq!(result.configuration.run_point.index, index);
            assert_eq!(result.configuration.run_point.count, 2);
        }
    }
}

fn transient_task() -> QueuedAnalysis {
    let config = rspice_simulation_contract::config::TransientAnalysisConfig {
        stop_time: 1.0e-6,
        step_time: 1.0e-9,
        start_time: 0.0,
        max_timestep: None,
        uic: false,
    };
    QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::Transient {
            stop_time: config.stop_time,
            step_time: config.step_time,
            start_time: config.start_time,
            max_timestep: config.max_timestep,
            uic: config.uic,
        },
        config: Some(AnalysisConfig::Transient(config)),
        spec_options: SpecExecutionOptions::default(),
        analysis_line: ".tran 1n 1u".to_owned(),
    }
}

fn temperature_task(temperatures_c: Vec<f64>) -> QueuedAnalysis {
    QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::Parametric,
        config: None,
        spec_options: SpecExecutionOptions {
            temp: Some(crate::sweeps::TempRunConfig {
                temperatures_c,
                base_mode: crate::sweeps::CornerBaseMode::Op,
            }),
            ..SpecExecutionOptions::default()
        },
        analysis_line: ".temp".to_owned(),
    }
}

fn monte_carlo_task() -> QueuedAnalysis {
    QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::MonteCarlo {
            variation_source:
                rspice_simulation_contract::mc_draft::McVariationSource::ParameterTolerance,
            params: vec!["RLOAD".to_owned()],
        },
        config: None,
        spec_options: SpecExecutionOptions::default(),
        analysis_line: ".mc 4 gauss 0.1 seed 17 params rload".to_owned(),
    }
}

fn corner_task(
    process_corners: Vec<rspice_vocabulary::product::ProcessCorner>,
    voltages: Vec<f64>,
    temperatures_c: Vec<f64>,
    full_matrix: bool,
) -> QueuedAnalysis {
    QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::Corner,
        config: None,
        spec_options: SpecExecutionOptions {
            corner: Some(crate::sweeps::CornerRunConfig {
                process_corners,
                voltages,
                supply_source_names: vec!["VDD".to_owned()],
                temperatures_c,
                full_matrix,
                nominal_voltage: Some(1.0),
                base_mode: crate::sweeps::CornerBaseMode::Op,
                model_bindings: Vec::new(),
                points: Vec::new(),
            }),
            ..SpecExecutionOptions::default()
        },
        analysis_line: ".corner".to_owned(),
    }
}

fn corner_binding(
    process: rspice_vocabulary::product::ProcessCorner,
    source_label: &str,
    saturation_current: &str,
) -> rspice_model_library::CornerModelBinding {
    rspice_model_library::CornerModelBinding {
        process,
        source_label: source_label.to_owned(),
        section: Some(process.short_name().to_owned()),
        materialized_model_cards: format!(".model DPROCESS D (IS={saturation_current})"),
    }
}

fn instance_id(name: &str) -> AnalysisInstanceId {
    const TEST_NAMESPACE: uuid::Uuid =
        uuid::Uuid::from_u128(0x3ce2_b258_0c75_55f0_96d4_8fc1_cadf_1384);
    AnalysisInstanceId::from_namespace(TEST_NAMESPACE, name.as_bytes())
}

fn prepared(name: &str, label: &str, task: QueuedAnalysis) -> PreparedTask {
    PreparedTask::new(
        instance_id(name),
        ObjectRevision::INITIAL,
        Vec::new(),
        label,
        task,
    )
}

fn prepared_with(
    name: &str,
    revision: ObjectRevision,
    dependencies: Vec<AnalysisInstanceId>,
    label: &str,
    task: QueuedAnalysis,
) -> PreparedTask {
    PreparedTask::new(instance_id(name), revision, dependencies, label, task)
}

fn parts() -> SnapshotParts {
    const TEST_NAMESPACE: uuid::Uuid =
        uuid::Uuid::from_u128(0xe6bc_c27a_6103_5327_b2ec_c759_b58a_8598);
    SnapshotParts {
        task_source_policy: TaskSourcePolicy::PreparedObservations,
        execution_limits: rspice_core::ResourceLimits::default(),
        measurement_references: Default::default(),
        data_files: Default::default(),
        intent: SimulationRunIntent::SimulateRunSet,
        simulation_plan_id: Some(SimulationPlanId::from_namespace(
            TEST_NAMESPACE,
            b"snapshot-test-plan",
        )),
        project_revision: 3,
        topology_revision: 4,
        source_digest: ContentDigest::from_bytes([1; 32]),
        reference_process: ProcessCorner::TT,
        reference_temperature_celsius: 27.0,
        run_set: None,
        tasks: vec![prepared("op", "DC Operating Point", task())],
        executable_netlist: "deck\n.op\n.end\n".to_owned(),
        save_policy: SavePolicy::RetainEngineProducedResults,
        model_identities: Vec::new(),
        project_model_sources: Vec::new(),
        specifications: Vec::new(),
        specification_policy: rspice_results::specification::PreparedSpecificationPolicy::default(),
        project_veriloga_runtimes: Default::default(),
        corner_veriloga_runtimes: Default::default(),
        target: ExecutionTargetCapabilities::current(),
        receipt: RunSourceReceipt::SchematicDrc(ContentDigest::from_bytes([4; 32])),
        advisories: Vec::new(),
        manual_source: None,
        cross_probe: None,
        touchstone_export: TouchstoneExportPolicy::disabled(),
        sealed_source_dependencies: Vec::new(),
        hdl_deck_directory: None,
        configuration: None,
    }
}

fn global_temperature_run_set(temperatures: &[&str]) -> PreparedRunSet {
    use rspice_simulation_contract::run_set::RunSetDimensionKind;

    let mut state = rspice_simulation_contract::run_set::RunSetState::pvt_fixture();
    for dimension in &mut state.dimensions {
        match dimension.kind() {
            RunSetDimensionKind::Parameter
            | RunSetDimensionKind::Source
            | RunSetDimensionKind::ProcessSection
            | RunSetDimensionKind::Supply => {
                dimension.enabled = false;
            }
            RunSetDimensionKind::Temperature => {
                dimension
                    .set_values(&temperatures.join("\n"))
                    .expect("the values read");
            }
        }
    }
    let contract = crate::sweeps::CornerRunConfig {
        temperatures_c: temperatures
            .iter()
            .map(|temperature| temperature.parse::<f64>().unwrap())
            .collect(),
        ..Default::default()
    };
    PreparedRunSet::new(state, contract, RunSetTargets::unchecked())
}

fn global_supply_temperature_run_set(supply: &str, temperature: &str) -> PreparedRunSet {
    use rspice_simulation_contract::run_set::RunSetDimensionKind;

    let mut state = rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    for dimension in &mut state.dimensions {
        match dimension.kind() {
            RunSetDimensionKind::Supply => {
                dimension.enabled = true;
                dimension.target = rspice_simulation_contract::run_set::AxisTarget::Supply {
                    sources: vec!["VDD".to_owned()],
                };
                dimension.set_values(supply).expect("the values read");
            }
            RunSetDimensionKind::Temperature => {
                dimension.enabled = true;
                dimension.set_values(temperature).expect("the values read");
            }
            _ => {}
        }
    }
    let contract = crate::sweeps::CornerRunConfig {
        voltages: vec![supply.parse().unwrap()],
        temperatures_c: vec![temperature.parse().unwrap()],
        nominal_voltage: Some(1.0),
        supply_source_names: vec!["VDD".to_owned()],
        ..Default::default()
    };
    PreparedRunSet::new(state, contract, RunSetTargets::unchecked())
}

fn reference_only_run_set() -> PreparedRunSet {
    let state = rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    PreparedRunSet::new(
        state,
        crate::sweeps::CornerRunConfig::default(),
        RunSetTargets::unchecked(),
    )
}

fn global_parameter_run_set(name: &str, values: &[&str]) -> PreparedRunSet {
    use rspice_simulation_contract::run_set::RunSetDimensionKind;

    let mut state = rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    let dimension = state
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Parameter)
        .expect("the default Run Set declares its CLOAD parameter template");
    dimension.target = rspice_simulation_contract::run_set::AxisTarget::Variable {
        name: Some(name.to_owned()),
    };
    dimension
        .set_values(&values.join("\n"))
        .expect("the values read");
    dimension.enabled = true;
    PreparedRunSet::new(
        state,
        crate::sweeps::CornerRunConfig::default(),
        RunSetTargets::unchecked(),
    )
}

fn global_source_run_set(name: &str, values: &[&str]) -> PreparedRunSet {
    use rspice_simulation_contract::run_set::{RunSetDimension, RunSetDimensionKind};

    let mut state = rspice_simulation_contract::run_set::RunSetState::pvt_fixture_off();
    let mut dimension =
        RunSetDimension::new("dimension-source-test", RunSetDimensionKind::Source, values);
    dimension.target = rspice_simulation_contract::run_set::AxisTarget::Source {
        name: Some(name.to_owned()),
    };
    state.dimensions.push(dimension);
    PreparedRunSet::new(
        state,
        crate::sweeps::CornerRunConfig::default(),
        RunSetTargets::unchecked(),
    )
}

/// A run set of one parameter axis per name in `names`, each over `values`.
fn global_parameter_space(names: &[&str], values: &str) -> PreparedRunSet {
    use rspice_simulation_contract::run_set::{
        AxisTarget, RunSetDimension, RunSetDimensionKind, RunSetState,
    };

    let mut state = RunSetState::default();
    for name in names {
        let mut dimension =
            RunSetDimension::new(format!("axis-{name}"), RunSetDimensionKind::Parameter, &[]);
        dimension.name = (*name).to_owned();
        dimension.target = AxisTarget::Variable {
            name: Some((*name).to_owned()),
        };
        dimension.set_values(values).expect("the values read");
        dimension.enabled = true;
        state.dimensions.push(dimension);
    }
    PreparedRunSet::new(
        state,
        crate::sweeps::CornerRunConfig::default(),
        RunSetTargets::unchecked(),
    )
}

const GB: u64 = 1024 * 1024 * 1024;

/// A machine with room for any run set these tests declare.
const ROOMY: RunSetRoom = RunSetRoom {
    installed_memory: 16 * GB,
    free_disk: Some(1024 * GB),
    results_bytes: 0,
};

/// A run set on the reader's own machine is as large as the machine holds:
/// three axes of 22 values are 10,648 points, which prepare on a machine with
/// room for them, where a fixed count of 10,000 runs used to stop them on any
/// machine. Where the host cannot say what it has, the fixed count bounds it.
#[test]
fn a_run_set_on_a_machine_with_room_is_not_stopped_at_a_fixed_count() {
    let run = |room| {
        let mut run = parts();
        run.executable_netlist = "space\n\
.param A=1 B=1 C=1\n\
V1 in 0 {A}\n\
R1 in out {B*1k}\n\
R2 out 0 {C*1k}\n\
.op\n\
.end\n"
            .to_owned();
        run.run_set = Some(global_parameter_space(&["A", "B", "C"], "1:22:1").in_room(room));
        run
    };

    let snapshot =
        PreparedRunSnapshot::new(run(Some(ROOMY))).expect("the machine holds the run set");
    assert_eq!(snapshot.tasks.len(), 22 * 22 * 22);

    let refused = PreparedRunSnapshot::new(run(None)).expect_err("the fixed count bounds it");
    assert!(refused.message().contains("10,000 runs"), "{refused}");
}

/// A run whose results need more disk than is free where results are kept is
/// refused before anything runs, saying what it needs and what there is.
#[test]
fn a_run_set_whose_results_need_more_disk_than_is_free_is_refused_with_the_numbers() {
    let mut run = parts();
    run.executable_netlist =
        "disk\n.param CLOAD=1p\nV1 in 0 1\nR1 in out 1k\nC1 out 0 {CLOAD}\n.op\n.end\n".to_owned();
    run.run_set = Some(
        global_parameter_run_set("CLOAD", &["2p", "20p"]).in_room(Some(RunSetRoom {
            free_disk: Some(2 * GB),
            results_bytes: 3 * GB,
            ..ROOMY
        })),
    );

    let refused = PreparedRunSnapshot::new(run).expect_err("the disk does not hold the results");

    assert_eq!(
        refused.message(),
        "This run's results need at least 3.0 GB of disk, more than the 2.0 GB free where \
         results are kept. Free some space, or narrow the run set."
    );
}

/// Each task keeps its own copy of its point's deck, so a run set whose
/// decks need more memory than the machine has is refused before any is
/// copied, saying what they need and what there is.
#[test]
fn a_run_set_whose_decks_need_more_memory_than_the_machine_has_is_refused_with_the_numbers() {
    let mut run = parts();
    // A deck of 2 MB: two points of it need about 4 MB.
    run.executable_netlist = format!(
        "memory\n* {}\n.param CLOAD=1p\nV1 in 0 1\nR1 in out 1k\nC1 out 0 {{CLOAD}}\n.op\n.end\n",
        "x".repeat(2 * 1024 * 1024)
    );
    run.run_set = Some(
        global_parameter_run_set("CLOAD", &["2p", "20p"]).in_room(Some(RunSetRoom {
            installed_memory: 3 * 1024 * 1024,
            ..ROOMY
        })),
    );

    let refused = PreparedRunSnapshot::new(run).expect_err("the machine does not hold the decks");

    assert_eq!(
        refused.message(),
        "This run set's 2 tasks hold about 4 MB of decks in memory, more than the 3 MB this \
         computer has. Narrow the run set, or switch analyses off."
    );
}

#[test]
fn global_run_set_expands_every_core_analysis_at_every_point() {
    let mut run = parts();
    run.tasks = vec![
        prepared("op", "DC Operating Point", task()),
        prepared("tran", "Transient", transient_task()),
    ];
    run.run_set = Some(global_temperature_run_set(&["-40", "125"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("global Run Set prepares");
    assert_eq!(snapshot.pvt_points.len(), 2);
    assert_eq!(snapshot.tasks.len(), 4);
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .filter_map(PreparedTask::pvt_point)
            .map(|point| point.temperature_celsius())
            .collect::<Vec<_>>(),
        vec![-40.0, 125.0, -40.0, 125.0],
    );

    let transient = snapshot
        .tasks
        .iter()
        .filter(|task| matches!(task.task.spec, AnalysisSpec::Transient { .. }))
        .collect::<Vec<_>>();
    assert_eq!(transient.len(), 2);
    assert_eq!(
        transient
            .iter()
            .map(|task| {
                task.execution_environment
                    .as_ref()
                    .unwrap()
                    .temperature_celsius
            })
            .collect::<Vec<_>>(),
        vec![-40.0, 125.0],
    );
    assert_ne!(transient[0].instance_id, transient[1].instance_id);
    assert_ne!(transient[0].config_digest, transient[1].config_digest);
}

/// LTspice 26.1.1 and QSPICE both draw `mc()` anew at every `.step` point:
/// eight points of `R1 a b {mc(1k,.05)}` into 1 kOhm read V(b) 0.488 to 0.509
/// and 0.489 to 0.509.
#[test]
fn a_run_set_point_of_a_sampling_deck_draws_its_own_values() {
    let deck = |options: &str| {
        format!(
            "draws\n.param x=0\nV1 a 0 1\nR1 a b {{mc(1k,.05)}}\nR2 b 0 1k\n{options}.op\n.end\n"
        )
    };
    let values = |netlist: String| {
        let mut run = parts();
        run.executable_netlist = netlist;
        run.run_set = Some(global_parameter_run_set(
            "x",
            &["0", "1", "2", "3", "4", "5", "6", "7"],
        ));
        let snapshot = PreparedRunSnapshot::new(run).expect("the Run Set prepares");
        snapshot
            .tasks
            .iter()
            .map(|task| {
                let parsed = crate::netlist_preparation::parse_runner_netlist_with_abort(
                    task.executable_netlist_override
                        .as_deref()
                        .expect("each point owns a deck"),
                    None,
                    &rspice_core::NoAbort,
                )
                .expect("the point deck parses");
                rspice_core::Engine::new(rspice_core::SimulationConfig::default())
                    .run_dc_op(&parsed)
                    .expect("the point solves")
                    .try_voltage_named("b")
                    .expect("the point reads its node")
            })
            .collect::<Vec<f64>>()
    };
    let nominal = values(deck(""));
    assert!(
        nominal.iter().all(|v| (v - 0.5).abs() < 1e-12),
        "{nominal:?}"
    );
    const SAMPLE: &str = ".options rspice_statistics=sample\n";
    let drawn = values(deck(SAMPLE));
    assert_eq!(drawn.len(), 8);
    for v in &drawn {
        assert!((0.4878..=0.5129).contains(v), "{drawn:?}");
    }
    let mut distinct = drawn.clone();
    distinct.sort_by(f64::total_cmp);
    distinct.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    assert_eq!(distinct.len(), drawn.len(), "every point draws: {drawn:?}");
    assert_eq!(
        drawn,
        values(deck(SAMPLE)),
        "a replay redraws the same sample"
    );
}

#[test]
fn global_parameter_axis_materializes_exact_point_decks_and_identities() {
    let mut run = parts();
    run.executable_netlist = "parameter axis\n\
.param CLOAD=1p\n\
V1 in 0 1\n\
R1 in out 1k\n\
C1 out 0 {CLOAD}\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(global_parameter_run_set("CLOAD", &["2p", "20p"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("parameter Run Set prepares");
    assert_eq!(snapshot.tasks.len(), 2);
    assert!(snapshot.tasks[0].label.contains("param CLOAD=2p"));
    assert!(snapshot.tasks[1].label.contains("param CLOAD=20p"));
    assert_ne!(snapshot.tasks[0].instance_id, snapshot.tasks[1].instance_id);
    assert_ne!(
        snapshot.tasks[0].config_digest,
        snapshot.tasks[1].config_digest
    );

    let decks = snapshot
        .tasks
        .iter()
        .map(|task| {
            task.executable_netlist_override
                .as_deref()
                .expect("each parameter point owns a deck")
        })
        .collect::<Vec<_>>();
    assert!(decks[0].contains(".param CLOAD=2p"));
    assert!(decks[1].contains(".param CLOAD=20p"));
    for deck in decks {
        let override_position = deck.rfind(".param CLOAD=").expect("override card");
        let end_position = deck.find(".end").expect("terminal card");
        assert!(override_position < end_position);
        rspice_core::Netlist::parse(deck).expect("point-specific deck remains executable");
    }
}

/// The point's value reaches a top-level transistor and one inside a
/// subcircuit alike, although the deck defines the parameter before both
/// read it and the point redefines it after them.
#[test]
fn global_parameter_axis_sizes_top_level_and_subcircuit_devices_at_every_point() {
    let mut run = parts();
    run.executable_netlist = "parameter axis on transistor length\n\
.param LVAL=0.5u\n\
.subckt cell d g\n\
M1 d g 0 0 nch L={LVAL} W=10u\n\
.ends\n\
VG g 0 1\n\
VTOP dtop 0 1\n\
M1 dtop g 0 0 nch L={LVAL} W=10u\n\
VSUB dsub 0 1\n\
X1 dsub g cell\n\
.model nch nmos level=1 vto=0.5 kp=100u\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(global_parameter_run_set("LVAL", &["0.25u", "1u", "2u"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("parameter Run Set prepares");
    assert_eq!(snapshot.tasks.len(), 3);
    for (task, length) in snapshot.tasks.iter().zip([0.25e-6, 1e-6, 2e-6]) {
        let result = crate::engine_bridge::EngineBridge::new()
            .run(
                task.task
                    .config
                    .as_ref()
                    .expect("configured operating point"),
                task.executable_netlist_override
                    .as_deref()
                    .expect("each parameter point owns a deck"),
            )
            .expect("parameter point solves");
        // Saturation at VGS=VDS=1: Id = KP/2 * W/L * (VGS-VTO)^2. The
        // drain-bulk junction adds about 1 pA beside the channel.
        let expected = 100e-6 / 2.0 * (10e-6 / length) * 0.25;
        for supply in ["I(VTOP)", "I(VSUB)"] {
            let drain = -result.measurement(supply).expect("supply current");
            assert!(
                (drain - expected).abs() <= 1e-6 * expected,
                "{} {supply}: {drain} A, expected {expected} A",
                task.label
            );
        }
    }
}

#[test]
fn global_source_axis_replaces_only_the_bound_independent_source_dc_value() {
    let mut run = parts();
    run.executable_netlist = "source axis\n\
VBIAS out 0 DC 1 AC 1\n\
R1 out 0 1k\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(global_source_run_set("VBIAS", &["0.5", "1.5"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("source Run Set prepares");
    assert_eq!(snapshot.tasks.len(), 2);
    assert!(snapshot.tasks[0].label.contains("source VBIAS=0.5"));
    assert!(snapshot.tasks[1].label.contains("source VBIAS=1.5"));
    let expected = [0.5, 1.5];
    for (task, expected_voltage) in snapshot.tasks.iter().zip(expected) {
        let deck = task
            .executable_netlist_override
            .as_deref()
            .expect("each source point owns a deck");
        assert!(deck.contains(&format!("VBIAS out 0 DC {expected_voltage}")));
        let result = crate::engine_bridge::EngineBridge::new()
            .run(
                task.task
                    .config
                    .as_ref()
                    .expect("configured operating point"),
                deck,
            )
            .expect("source point solves");
        let output_voltage = result.measurement("V(out)").expect("output node");
        let crate::results::SimulationResult::DcOp(_) = result else {
            panic!("operating point result")
        };
        assert!((output_voltage - expected_voltage).abs() < 1e-12);
    }
}

/// Two points of a design-variable sweep share their process, supply and
/// temperature; the swept value is all that tells their results apart, so
/// the attributed point keeps it exactly as the run set wrote it, and the two
/// points are not the same point.
#[test]
fn a_run_set_parameter_sweep_attributes_each_point_its_own_value() {
    use rspice_results::provenance::{AnalysisResultSweptAxis, AnalysisResultSweptValue};

    let mut run = parts();
    run.executable_netlist = "parameter axis\n\
.param CLOAD=1p\n\
V1 in 0 1\n\
R1 in out 1k\n\
C1 out 0 {CLOAD}\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(global_parameter_run_set("CLOAD", &["2p", "20p"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("parameter Run Set prepares");
    let points = snapshot
        .tasks
        .iter()
        .map(|task| task.pvt_point().expect("each point's task is attributed"))
        .collect::<Vec<_>>();
    assert_eq!(points.len(), 2);
    let swept = |value: &str| {
        vec![AnalysisResultSweptValue {
            axis: AnalysisResultSweptAxis::Parameter,
            name: "CLOAD".to_owned(),
            value: value.to_owned(),
        }]
    };
    assert_eq!(points[0].swept_values(), swept("2p").as_slice());
    assert_eq!(points[1].swept_values(), swept("20p").as_slice());
    assert_eq!(points[0].process(), points[1].process());
    assert_eq!(points[0].supply_voltage(), points[1].supply_voltage());
    assert_eq!(
        points[0].temperature_celsius().to_bits(),
        points[1].temperature_celsius().to_bits()
    );
    assert_eq!(points[0].corner_contract(), points[1].corner_contract());
    assert_ne!(points[0], points[1]);
}

/// A source axis's value is attributed as a source's, not a parameter's.
#[test]
fn a_run_set_source_sweep_attributes_each_point_its_source_value() {
    use rspice_results::provenance::{AnalysisResultSweptAxis, AnalysisResultSweptValue};

    let mut run = parts();
    run.executable_netlist = "source axis\n\
VBIAS out 0 DC 1 AC 1\n\
R1 out 0 1k\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(global_source_run_set("VBIAS", &["0.5", "1.5"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("source Run Set prepares");
    let swept = snapshot
        .tasks
        .iter()
        .map(|task| {
            task.pvt_point()
                .expect("each point's task is attributed")
                .swept_values()
                .to_vec()
        })
        .collect::<Vec<_>>();
    let source = |value: &str| {
        vec![AnalysisResultSweptValue {
            axis: AnalysisResultSweptAxis::Source,
            name: "VBIAS".to_owned(),
            value: value.to_owned(),
        }]
    };
    assert_eq!(swept, vec![source("0.5"), source("1.5")]);
}

#[test]
fn global_run_set_refuses_an_analysis_with_a_nested_point_declaration() {
    let mut run = parts();
    run.tasks = vec![prepared(
        "temperature",
        "Temperature",
        temperature_task(vec![-40.0, 125.0]),
    )];
    run.run_set = Some(global_temperature_run_set(&["-40", "125"]));

    let error =
        PreparedRunSnapshot::new(run).expect_err("nested spec-driven sweep must fail closed");
    // Both sides of the collision, named: the analysis that expands its own
    // points, and the size of the declared space it would be crossed with.
    assert!(
        error.message().contains("expands its own points"),
        "{error}"
    );
    assert!(error.message().contains("Temperature"), "{error}");
    assert!(
        error.message().contains("2 points"),
        "the refusal must state how large the declared space is: {error}"
    );
}

#[test]
fn source_binding_does_not_rewrite_a_same_named_subcircuit_element() {
    let mut run = parts();
    run.executable_netlist = "scoped source axis\n\
.subckt CELL pin\n\
VBIAS pin 0 2\n\
.ends CELL\n\
VBIAS out 0 1\n\
R1 out 0 1k\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(global_source_run_set("VBIAS", &["0.5"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("scoped source binding prepares");
    let deck = snapshot.tasks[0]
        .executable_netlist_override
        .as_deref()
        .expect("point deck");
    assert!(deck.contains("VBIAS pin 0 2"));
    assert!(deck.contains("VBIAS out 0 0.5"));
}

#[test]
fn global_run_set_materializes_environment_for_spec_driven_analysis() {
    let mut run = parts();
    run.executable_netlist = "spec point\n\
VDD out 0 DC 1 AC 1\n\
R1 out 0 1k\n\
.end\n"
        .to_owned();
    run.tasks = vec![prepared(
        "ac-data",
        "AC Data",
        QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::AcData {
                table_name: "FREQS".to_owned(),
                frequencies: vec![1.0e3],
                table_options: Default::default(),
            },
            config: None,
            spec_options: SpecExecutionOptions::default(),
            analysis_line: ".ac data=FREQS".to_owned(),
        },
    )];
    run.run_set = Some(global_supply_temperature_run_set("0.9", "125"));

    let snapshot = PreparedRunSnapshot::new(run).expect("spec-driven Run Set prepares");
    assert_eq!(snapshot.tasks.len(), 1);
    let task = &snapshot.tasks[0];
    let environment = task
        .execution_environment
        .as_ref()
        .expect("point environment remains authenticated");
    assert_eq!(environment.temperature_celsius, 125.0);
    assert_eq!(environment.supply_voltage, Some(0.9));
    let deck = task
        .executable_netlist_override
        .as_deref()
        .expect("spec task owns an exact point deck");
    assert!(deck.contains("VDD out 0 DC 0.9 AC 1"));
    assert!(deck.contains(".OPTIONS TEMP=125"));
    let parsed = rspice_core::Netlist::parse(deck).expect("point deck parses");
    assert_eq!(parsed.options.temp, Some(125.0));
}

#[test]
fn global_run_set_rebinds_dependencies_to_the_same_point() {
    let original_op = instance_id("op");
    let mut run = parts();
    run.tasks = vec![
        prepared("op", "DC Operating Point", task()),
        prepared_with(
            "tran",
            ObjectRevision::INITIAL,
            vec![original_op],
            "Transient",
            transient_task(),
        ),
    ];
    run.run_set = Some(global_temperature_run_set(&["-40", "125"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("global dependency graph prepares");
    let op = snapshot
        .tasks
        .iter()
        .filter(|task| matches!(task.task.config.as_ref(), Some(AnalysisConfig::DcOp(_))))
        .collect::<Vec<_>>();
    let transient = snapshot
        .tasks
        .iter()
        .filter(|task| {
            matches!(
                task.task.config.as_ref(),
                Some(AnalysisConfig::Transient(_))
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(op.len(), 2);
    assert_eq!(transient.len(), 2);
    assert_eq!(transient[0].dependencies(), &[op[0].instance_id()]);
    assert_eq!(transient[1].dependencies(), &[op[1].instance_id()]);
}

#[test]
fn global_run_set_expands_monte_carlo_at_every_point() {
    let mut run = parts();
    run.executable_netlist = "Monte Carlo PVT\n\
.param rload=1k\n\
V1 out 0 1\n\
R1 out 0 {rload}\n\
.mc 4 gauss 0.1 seed 17 params rload\n\
.end\n"
        .to_owned();
    run.tasks = vec![prepared("mc", "Monte Carlo", monte_carlo_task())];
    run.run_set = Some(global_temperature_run_set(&["-40", "125"]));

    let snapshot = PreparedRunSnapshot::new(run).expect("global Monte Carlo Run Set prepares");
    assert_eq!(snapshot.tasks.len(), 2);
    assert!(
        snapshot
            .tasks
            .iter()
            .all(|task| matches!(task.task.spec, AnalysisSpec::MonteCarlo { .. }))
    );
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .map(|task| {
                task.execution_environment
                    .as_ref()
                    .unwrap()
                    .temperature_celsius
            })
            .collect::<Vec<_>>(),
        vec![-40.0, 125.0],
    );
    assert_ne!(snapshot.tasks[0].instance_id, snapshot.tasks[1].instance_id);
    assert_ne!(
        snapshot.tasks[0].config_digest,
        snapshot.tasks[1].config_digest
    );
}

#[test]
fn reference_only_run_set_accepts_a_spec_driven_analysis_without_an_environment() {
    let mut run = parts();
    run.tasks = vec![prepared(
        "ac-data",
        "AC Data",
        QueuedAnalysis {
            numeric_override: None,
            spec: AnalysisSpec::AcData {
                table_name: "FREQS".to_owned(),
                frequencies: vec![1.0e3, 1.0e6],
                table_options: Default::default(),
            },
            config: None,
            spec_options: SpecExecutionOptions::default(),
            analysis_line: ".ac data=FREQS".to_owned(),
        },
    )];
    run.run_set = Some(reference_only_run_set());

    let snapshot = PreparedRunSnapshot::new(run).expect("reference-only Run Set prepares");
    assert_eq!(snapshot.tasks.len(), 1);
    assert!(snapshot.tasks[0].execution_environment.is_none());
    assert!(matches!(
        snapshot.tasks[0].task.spec,
        AnalysisSpec::AcData { .. }
    ));
}

#[test]
fn reference_only_run_set_preserves_an_analysis_owned_temperature_declaration() {
    let mut run = parts();
    run.tasks = vec![prepared(
        "temperature",
        "Temperature",
        temperature_task(vec![-40.0, 125.0]),
    )];
    run.run_set = Some(reference_only_run_set());

    let snapshot = PreparedRunSnapshot::new(run)
        .expect("a reference-only global space delegates to the analysis declaration");
    assert_eq!(snapshot.tasks.len(), 3);
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .filter_map(PreparedTask::pvt_point)
            .map(|point| point.temperature_celsius())
            .collect::<Vec<_>>(),
        vec![-40.0, 125.0],
    );
    assert!(matches!(
        snapshot.tasks.last().unwrap().task.spec,
        AnalysisSpec::Parametric
    ));
}

fn project_runtime() -> crate::veriloga::PreparedVerilogARuntime {
    let project_id = rspice_vocabulary::product::ProjectId::new();
    let bundle = rspice_design::project_sources::ProjectSourceBundle::try_new(
            rspice_design::project_sources::ProjectSourceOwner::ProjectWide,
            "file_name_differs.va",
            "module snapshot_owned(p, n); inout p, n; electrical p, n; analog I(p,n) <+ V(p,n); endmodule\n",
            [],
            [],
        )
        .unwrap();
    let (compilation, _) = crate::project_veriloga::receipt::compile_project_bundle_receipt(
        project_id,
        &bundle,
        Some("snapshot_owned"),
    )
    .unwrap();
    compilation.prepare_runtime(project_id, &bundle).unwrap()
}

fn pdk_package_runtime() -> crate::veriloga::PreparedVerilogARuntime {
    let (archive, authority) = crate::pdk::test_fixtures::fixture_archive_with_veriloga();
    let mut registry = crate::pdk::PdkTechnologyRegistry::default();
    registry
        .install_archive_bytes(&archive, &authority, "Prepare PDK runtime snapshot fixture")
        .unwrap();
    let package = registry.validated_packages()[0].clone();
    let sealed = registry
        .seal_model_sources_for_binding(&package.binding(), package.archive_digest())
        .unwrap();
    crate::veriloga::compile_pdk_source_runtime(
        &sealed.as_parts().binding,
        sealed.as_parts().archive_digest,
        &sealed.as_parts().veriloga_artifacts,
        &sealed.as_parts().veriloga_bindings[0],
    )
    .unwrap()
}

#[test]
fn snapshot_rejects_positive_area_model_bin_overlap_before_dispatch() {
    let mut ambiguous = parts();
    ambiguous.executable_netlist = "ambiguous binned mosfet\n\
         V1 d 0 1\n\
         M1 d d 0 0 NCH W=1u L=0.5u\n\
         .model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.7u WMIN=0.5u WMAX=2u VTO=0.4\n\
         .model NCH.1 NMOS LEVEL=1 LMIN=0.4u LMAX=1.2u WMIN=0.5u WMAX=2u VTO=0.9\n\
         .op\n\
         .end\n"
        .to_owned();

    let error = PreparedRunSnapshot::new(ambiguous)
        .expect_err("an ambiguous model-bin instance must never reach dispatch");
    assert_eq!(error.stage(), PreparationStage::ModelBindings);
    assert!(error.message().contains("MOSFET 'M1'"));
    assert!(error.message().contains("model family 'NCH' is ambiguous"));
}

#[test]
fn standalone_connection_snapshot_requires_library_binding_and_provenance() {
    let (sources, deck) = crate::veriloga::tests::standalone_connection_fixture();
    let exact = || {
        let mut input = parts();
        input.tasks = vec![prepared("tran", "Transient", transient_task())];
        input.executable_netlist = deck.replace(".tran 0.2n 2n", ".tran 1n 1u");
        input.project_veriloga_runtimes = sources.clone();
        input
    };
    let snapshot = PreparedRunSnapshot::new(exact()).unwrap();
    assert_eq!(snapshot.metadata().model_identity_count, 2);
    assert!(snapshot.model_identities.iter().any(|identity| {
        identity
            .label
            .starts_with("model-library-veriloga-connections:")
    }));

    let mut missing_payload = exact();
    missing_payload.project_veriloga_runtimes =
        crate::veriloga::PreparedVerilogARuntimeSet::try_new(
            sources.device_runtimes().cloned().collect(),
        )
        .unwrap();
    assert_eq!(
        PreparedRunSnapshot::new(missing_payload)
            .unwrap_err()
            .stage(),
        PreparationStage::ModelBindings
    );
    let mut missing_directive = exact();
    missing_directive.executable_netlist = missing_directive
        .executable_netlist
        .lines()
        .filter(|line| !line.ends_with(" UI_CONNECTIONS"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        PreparedRunSnapshot::new(missing_directive)
            .unwrap_err()
            .stage(),
        PreparationStage::ModelBindings
    );
}

#[test]
fn snapshot_requires_the_exact_aliased_project_runtime_directive() {
    let runtime = project_runtime();
    let mut missing = parts();
    missing.project_veriloga_runtimes =
        crate::veriloga::PreparedVerilogARuntimeSet::try_new(vec![runtime.clone()]).unwrap();
    assert!(matches!(
        PreparedRunSnapshot::new(missing),
        Err(error) if error.stage() == PreparationStage::ModelBindings
    ));

    let directive = crate::netlist_preparation::project_veriloga_directive(
        runtime.source_key(),
        runtime.netlist_alias(),
    );
    let mut suffixed = parts();
    suffixed.executable_netlist = format!("deck\n{directive} unexpected\n.op\n.end\n");
    suffixed.project_veriloga_runtimes =
        crate::veriloga::PreparedVerilogARuntimeSet::try_new(vec![runtime.clone()]).unwrap();
    assert!(PreparedRunSnapshot::new(suffixed).is_err());

    let mut exact = parts();
    exact.executable_netlist = format!("deck\n{directive}\n.op\n.end\n");
    exact.project_veriloga_runtimes =
        crate::veriloga::PreparedVerilogARuntimeSet::try_new(vec![runtime]).unwrap();
    assert!(PreparedRunSnapshot::new(exact).is_ok());
}

#[test]
fn snapshot_binds_pdk_veriloga_runtime_and_archive_provenance() {
    let runtime = pdk_package_runtime();
    assert!(
        runtime
            .provenance_label()
            .starts_with("pdk-veriloga:__rspice_pdk__/")
    );
    let directive = crate::netlist_preparation::project_veriloga_directive(
        runtime.source_key(),
        runtime.netlist_alias(),
    );
    let mut prepared = parts();
    prepared.executable_netlist = format!("PDK runtime\n{directive}\n.op\n.end\n");
    prepared.project_veriloga_runtimes =
        crate::veriloga::PreparedVerilogARuntimeSet::try_new(vec![runtime]).unwrap();
    let snapshot = PreparedRunSnapshot::new(prepared).expect("PDK runtime snapshot validates");
    assert_eq!(snapshot.metadata().model_identity_count, 1);
}

#[test]
fn snapshot_rejects_unsealed_or_duplicate_veriloga_directives() {
    let runtime = project_runtime();
    let directive = crate::netlist_preparation::project_veriloga_directive(
        runtime.source_key(),
        runtime.netlist_alias(),
    );
    let runtime_set = crate::veriloga::PreparedVerilogARuntimeSet::try_new(vec![runtime]).unwrap();

    let mut unsealed = parts();
    unsealed.executable_netlist = format!(
        "deck\n{directive}\n.veriloga \"__rspice_project__/foreign.va\" FOREIGN\n.op\n.end\n"
    );
    unsealed.project_veriloga_runtimes = runtime_set.clone();
    assert!(matches!(
        PreparedRunSnapshot::new(unsealed),
        Err(error) if error.stage() == PreparationStage::ModelBindings
    ));

    let mut duplicated = parts();
    duplicated.executable_netlist = format!("deck\n{directive}\n{directive}\n.op\n.end\n");
    duplicated.project_veriloga_runtimes = runtime_set;
    assert!(matches!(
        PreparedRunSnapshot::new(duplicated),
        Err(error) if error.stage() == PreparationStage::ModelBindings
    ));
}

#[test]
fn task_order_changes_snapshot_identity() {
    let mut two = parts();
    two.tasks
        .push(prepared("tran", "Transient", transient_task()));
    let ordered = PreparedRunSnapshot::new(two).expect("ordered snapshot");

    let mut reversed = parts();
    reversed.tasks = vec![
        prepared("tran", "Transient", transient_task()),
        prepared("op", "DC Operating Point", task()),
    ];
    let reversed = PreparedRunSnapshot::new(reversed).expect("reversed snapshot");

    assert_ne!(ordered.digest(), reversed.digest());
}

#[test]
fn owning_plan_identity_is_authenticated_and_required_for_plan_dispatch() {
    const OTHER_PLAN_NAMESPACE: uuid::Uuid =
        uuid::Uuid::from_u128(0xb77a_31fd_d31e_54f4_9507_1b1a_26ce_53fa);
    let first = PreparedRunSnapshot::new(parts()).expect("first plan snapshot");
    let mut changed = parts();
    changed.simulation_plan_id = Some(SimulationPlanId::from_namespace(
        OTHER_PLAN_NAMESPACE,
        b"other-plan",
    ));
    let changed = PreparedRunSnapshot::new(changed).expect("changed plan snapshot");
    assert_ne!(first.digest(), changed.digest());

    let mut missing = parts();
    missing.simulation_plan_id = None;
    let error = PreparedRunSnapshot::new(missing)
        .expect_err("plan dispatch without an owning plan must fail closed");
    assert_eq!(error.stage(), PreparationStage::Authorization);
    assert!(error.message().contains("simulation plan identity"));
}

#[test]
fn task_revision_and_exact_dependency_graph_change_snapshot_identity() {
    let mut independent = parts();
    independent
        .tasks
        .push(prepared("tran", "Transient", transient_task()));
    let independent = PreparedRunSnapshot::new(independent).expect("independent task snapshot");

    let mut dependent = parts();
    dependent.tasks.push(prepared_with(
        "tran",
        ObjectRevision::INITIAL,
        vec![instance_id("op")],
        "Transient",
        transient_task(),
    ));
    let dependent = PreparedRunSnapshot::new(dependent).expect("dependent task snapshot");
    assert_ne!(independent.digest(), dependent.digest());

    let base_revision = PreparedRunSnapshot::new(parts()).expect("base revision snapshot");
    let mut revised = parts();
    revised.tasks[0] = prepared_with(
        "op",
        ObjectRevision::new(2).expect("revision two"),
        Vec::new(),
        "DC Operating Point",
        task(),
    );
    let revised = PreparedRunSnapshot::new(revised).expect("revised task snapshot");
    assert_ne!(base_revision.digest(), revised.digest());
}

#[test]
fn snapshot_rejects_mixed_task_source_revisions() {
    let mut mixed = parts();
    mixed.tasks.push(prepared_with(
        "tran",
        ObjectRevision::new(2).expect("revision two"),
        Vec::new(),
        "Transient",
        transient_task(),
    ));

    let error =
        PreparedRunSnapshot::new(mixed).expect_err("one frozen run cannot mix source revisions");
    assert_eq!(error.stage(), PreparationStage::AnalysisPlan);
    assert!(error.message().contains("cannot mix source revisions"));
}

#[test]
fn snapshot_rejects_duplicate_ids_and_duplicate_dependency_edges() {
    let mut empty = parts();
    empty.tasks.clear();
    let error = PreparedRunSnapshot::new(empty).expect_err("empty graph must fail");
    assert!(error.message().contains("at least one analysis"));

    let mut duplicate_id = parts();
    duplicate_id
        .tasks
        .push(prepared("op", "Duplicate OP", task()));
    let error = PreparedRunSnapshot::new(duplicate_id).expect_err("duplicate ID must fail");
    assert!(error.message().contains("duplicate analysis instance"));

    let mut duplicate_edge = parts();
    duplicate_edge.tasks.push(prepared_with(
        "tran",
        ObjectRevision::INITIAL,
        vec![instance_id("op"), instance_id("op")],
        "Transient",
        transient_task(),
    ));
    let error = PreparedRunSnapshot::new(duplicate_edge).expect_err("duplicate edge must fail");
    assert!(error.message().contains("duplicate dependency"));
}

#[test]
fn snapshot_rejects_self_dangling_later_and_cyclic_dependencies() {
    let mut self_edge = parts();
    self_edge.tasks[0].dependencies = vec![instance_id("op")];
    let error = PreparedRunSnapshot::new(self_edge).expect_err("self edge must fail");
    assert!(error.message().contains("depend on itself"));

    let mut dangling = parts();
    dangling.tasks[0].dependencies = vec![instance_id("missing")];
    let error = PreparedRunSnapshot::new(dangling).expect_err("dangling edge must fail");
    assert!(error.message().contains("missing dependency"));

    let mut later = parts();
    later.tasks = vec![
        prepared_with(
            "tran",
            ObjectRevision::INITIAL,
            vec![instance_id("op")],
            "Transient",
            transient_task(),
        ),
        prepared("op", "DC Operating Point", task()),
    ];
    let error = PreparedRunSnapshot::new(later).expect_err("later edge must fail");
    assert!(error.message().contains("must appear earlier"));

    let mut cycle = parts();
    cycle.tasks = vec![
        prepared_with(
            "op",
            ObjectRevision::INITIAL,
            vec![instance_id("tran")],
            "DC Operating Point",
            task(),
        ),
        prepared_with(
            "tran",
            ObjectRevision::INITIAL,
            vec![instance_id("op")],
            "Transient",
            transient_task(),
        ),
    ];
    let error = PreparedRunSnapshot::new(cycle).expect_err("cycle must fail");
    assert!(error.message().contains("dependency cycle"));
}

#[test]
fn source_content_change_changes_snapshot_identity_without_revision_change() {
    let first = PreparedRunSnapshot::new(parts()).expect("first snapshot");
    let mut changed = parts();
    changed.executable_netlist = "deck\n.op\nR1 out 0 1k\n.end\n".to_owned();
    changed.source_digest = ContentDigest::from_bytes([9; 32]);
    let changed = PreparedRunSnapshot::new(changed).expect("changed snapshot");
    assert_ne!(first.digest(), changed.digest());
}

#[test]
fn retained_op_state_must_match_the_prepared_executable_source() {
    use rspice_results::operating_point::OpPreviousState;
    use rspice_simulation_contract::config::OpInitialGuess;
    use rspice_simulation_contract::config::OpNodeInitialization;

    let mut matching = parts();
    let previous = OpPreviousState {
        source_content_digest: crate::execution_identity::operating_point_effective_source_digest(
            &matching.executable_netlist,
            rspice_simulation_contract::config::OpRunPointContext::default(),
        ),
        producer_snapshot_digest: ContentDigest::from_bytes([2; 32]),
        producer_result_digest: ContentDigest::from_bytes([3; 32]),
        node_names: vec!["out".to_owned()],
        branch_names: Vec::new(),
        solution: vec![1.25],
    };
    let config = rspice_simulation_contract::config::OpConfig {
        initial_guess: OpInitialGuess::PreviousConverged,
        node_initialization: OpNodeInitialization::IgnoreIcAndNodeset,
        previous_state: Some(previous.clone()),
        ..Default::default()
    };
    let mut spec = AnalysisSpec::dc_op();
    let AnalysisSpec::DcOp {
        initial_guess,
        node_initialization,
        previous_state,
        ..
    } = &mut spec
    else {
        unreachable!("current OP constructor returns the configured variant");
    };
    *initial_guess = OpInitialGuess::PreviousConverged;
    *node_initialization = OpNodeInitialization::IgnoreIcAndNodeset;
    *previous_state = Some(previous);
    let retained_task = QueuedAnalysis {
        numeric_override: None,
        spec,
        config: Some(AnalysisConfig::DcOp(config)),
        spec_options: SpecExecutionOptions::default(),
        analysis_line: ".op".to_owned(),
    };

    matching.tasks = vec![prepared("op", "DC Operating Point", retained_task.clone())];
    PreparedRunSnapshot::new(matching).expect("matching source-bound state");

    let mut changed = parts();
    changed.executable_netlist = "deck\nR1 out 0 1k\n.op\n.end\n".to_owned();
    changed.source_digest = ContentDigest::from_bytes([9; 32]);
    changed.tasks = vec![prepared("op", "DC Operating Point", retained_task)];
    let mut compatible = parts();
    compatible.executable_netlist = changed.executable_netlist.clone();
    compatible.source_digest = changed.source_digest;
    let mut task = changed.tasks[0].task.clone();
    let error = PreparedRunSnapshot::new(changed)
        .expect_err("stale retained state must fail before dispatch");
    assert_eq!(error.stage(), PreparationStage::AnalysisPlan);
    assert!(error.message().contains("different executable source"));
    let AnalysisSpec::DcOp { initial_guess, .. } = &mut task.spec else {
        unreachable!()
    };
    *initial_guess = OpInitialGuess::PreviousCompatible;
    let Some(AnalysisConfig::DcOp(config)) = &mut task.config else {
        unreachable!()
    };
    config.initial_guess = OpInitialGuess::PreviousCompatible;
    compatible.tasks = vec![prepared("op", "DC Operating Point", task)];
    PreparedRunSnapshot::new(compatible).expect("explicit compatible-circuit startup permits changed source; execution validates identities");
}

#[test]
fn retained_soa_context_must_match_the_prepared_executable_source() {
    use rspice_simulation_contract::config::OpDeviceDetail;

    let soa_source = ContentDigest::from_bytes([1; 32]);
    let config = rspice_simulation_contract::config::OpConfig {
        device_detail: OpDeviceDetail::ViolationsOnly,
        violation_devices: vec!["M1".to_owned()],
        violation_source_content_digest: Some(soa_source),
        ..Default::default()
    };
    let mut spec = AnalysisSpec::dc_op();
    let AnalysisSpec::DcOp {
        device_detail,
        violation_devices,
        violation_source_content_digest,
        ..
    } = &mut spec
    else {
        unreachable!("current OP constructor returns the configured variant");
    };
    *device_detail = OpDeviceDetail::ViolationsOnly;
    *violation_devices = vec!["M1".to_owned()];
    *violation_source_content_digest = Some(soa_source);
    let retained_task = QueuedAnalysis {
        numeric_override: None,
        spec,
        config: Some(AnalysisConfig::DcOp(config)),
        spec_options: SpecExecutionOptions::default(),
        analysis_line: ".op".to_owned(),
    };

    let mut matching = parts();
    matching.tasks = vec![prepared("op", "DC Operating Point", retained_task.clone())];
    PreparedRunSnapshot::new(matching).expect("matching source-bound SOA context");

    let mut changed = parts();
    changed.source_digest = ContentDigest::from_bytes([9; 32]);
    changed.tasks = vec![prepared("op", "DC Operating Point", retained_task)];
    let error = PreparedRunSnapshot::new(changed)
        .expect_err("stale retained SOA evidence must fail before dispatch");
    assert_eq!(error.stage(), PreparationStage::AnalysisPlan);
    assert!(error.message().contains("SOA violation evidence"));
}

#[test]
fn target_capability_change_changes_snapshot_identity() {
    let first = PreparedRunSnapshot::new(parts()).expect("first snapshot");
    let mut changed = parts();
    changed.target.cancellable = !changed.target.cancellable;
    let changed = PreparedRunSnapshot::new(changed).expect("changed target snapshot");
    assert_ne!(first.digest(), changed.digest());
}

#[test]
fn automatic_export_policy_is_authenticated_by_snapshot_identity() {
    let first = PreparedRunSnapshot::new(parts()).expect("disabled export snapshot");
    let mut changed = parts();
    changed.touchstone_export =
        TouchstoneExportPolicy::enabled(2, PathBuf::from("sealed-output"), OsString::from("amp"))
            .expect("valid export policy");
    let changed = PreparedRunSnapshot::new(changed).expect("enabled export snapshot");

    assert_ne!(first.digest(), changed.digest());
    assert_eq!(
        changed
            .touchstone_export
            .output_path(12, 3, 4)
            .expect("enabled output path"),
        PathBuf::from("sealed-output").join("amp_run0012_sp03.s4p")
    );
}

#[test]
fn model_identity_set_order_does_not_change_snapshot_identity() {
    let first_identity = ModelSourceIdentity::new("first", ContentDigest::from_bytes([0x11; 32]));
    let second_identity = ModelSourceIdentity::new("second", ContentDigest::from_bytes([0x22; 32]));
    let mut forward = parts();
    forward.model_identities = vec![first_identity.clone(), second_identity.clone()];
    let forward = PreparedRunSnapshot::new(forward).expect("forward snapshot");
    let mut reverse = parts();
    reverse.model_identities = vec![second_identity, first_identity];
    let reverse = PreparedRunSnapshot::new(reverse).expect("reverse snapshot");
    assert_eq!(forward.digest(), reverse.digest());
}

#[test]
fn pvt_metadata_counts_the_exact_full_corner_matrix_declared_by_one_task() {
    use rspice_vocabulary::product::ProcessCorner;
    let mut matrix = parts();
    let mut corner = corner_task(
        vec![ProcessCorner::TT, ProcessCorner::FF],
        vec![0.9, 1.1],
        vec![-40.0, 125.0],
        true,
    );
    corner
        .spec_options
        .corner
        .as_mut()
        .expect("corner config")
        .model_bindings = vec![corner_binding(ProcessCorner::FF, "ff.lib", "1e-11")];
    matrix.tasks = vec![prepared("corner", "Corner", corner)];

    let snapshot = PreparedRunSnapshot::new(matrix).expect("full corner matrix snapshot");
    assert_eq!(snapshot.pvt_points.len(), 8);
    assert_eq!(snapshot.metadata().pvt_point_count, 8);
    // Nine tasks for eight declared points: the eight solves, then the
    // declaration, whose turn assembles the family and reaches no engine. The
    // declaration used to sit beside the points and solve all eight again
    // inside its own executor, so the sweep cost sixteen solves. What counts
    // the solves is the number of tasks carrying a point.
    assert_eq!(snapshot.tasks.len(), 9);
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .filter(|task| task.declared_point.is_some())
            .count(),
        8,
        "one solve per declared point, and a ninth task that solves nothing"
    );
    assert!(
        snapshot
            .tasks
            .iter()
            .take(8)
            .all(|task| task.declared_point.is_some() && task.pvt_point.is_some()),
        "every solving task is one attributed point of the declaration"
    );
    // Last, not first. Retained results must stay an ordered prefix of this
    // list even when a run stops part-way, and the assembly cannot produce a
    // result before its points have produced theirs.
    let assembly = snapshot.tasks.last().expect("nine expanded tasks");
    assert!(matches!(assembly.task.spec, AnalysisSpec::Corner));
    assert!(assembly.declared_point.is_none() && assembly.pvt_point.is_none());
}

/// A diagonal sweep pairs the axes index by index, and axes of different
/// non-scalar lengths have no such pairing.
///
/// This used to expand by modular arithmetic: two processes against three
/// voltages produced a third point whose process silently wrapped back to the
/// first, so the manifest recorded a corner the plan never declared. The
/// expansion now refuses it, and a scalar axis — which is genuinely shared by
/// every point — still pairs with any length.
#[test]
fn a_diagonal_corner_sweep_refuses_unequal_axes_and_shares_a_scalar_one() {
    use rspice_vocabulary::product::ProcessCorner;

    let mut unequal = parts();
    let mut corner = corner_task(
        vec![ProcessCorner::SS, ProcessCorner::FF],
        vec![0.9, 1.0, 1.1],
        vec![-40.0, 125.0],
        false,
    );
    corner
        .spec_options
        .corner
        .as_mut()
        .expect("corner config")
        .model_bindings = vec![
        corner_binding(ProcessCorner::SS, "ss.lib", "1e-13"),
        corner_binding(ProcessCorner::FF, "ff.lib", "1e-11"),
    ];
    unequal.tasks = vec![prepared("corner", "Corner", corner)];

    let error = PreparedRunSnapshot::new(unequal)
        .expect_err("2 processes, 3 voltages and 2 temperatures have no diagonal pairing");
    assert!(
        format!("{error}").contains("equal non-scalar axis lengths"),
        "{error}"
    );

    let mut paired = parts();
    let mut corner = corner_task(
        vec![ProcessCorner::SS, ProcessCorner::FF],
        vec![1.0],
        vec![-40.0, 125.0],
        false,
    );
    corner
        .spec_options
        .corner
        .as_mut()
        .expect("corner config")
        .model_bindings = vec![
        corner_binding(ProcessCorner::SS, "ss.lib", "1e-13"),
        corner_binding(ProcessCorner::FF, "ff.lib", "1e-11"),
    ];
    paired.tasks = vec![prepared("corner", "Corner", corner)];

    let snapshot = PreparedRunSnapshot::new(paired).expect("diagonal corner snapshot");
    assert_eq!(snapshot.pvt_points.len(), 2);
    assert_eq!(snapshot.pvt_points[0].process, ProcessCorner::SS);
    assert_eq!(snapshot.pvt_points[0].voltage, Some(1.0));
    assert_eq!(snapshot.pvt_points[0].temperature_celsius, -40.0);
    assert_eq!(snapshot.pvt_points[1].process, ProcessCorner::FF);
    assert_eq!(snapshot.pvt_points[1].voltage, Some(1.0));
    assert_eq!(snapshot.pvt_points[1].temperature_celsius, 125.0);
}

/// A `.STEP` member that varies only the temperature is a point of the run's
/// PVT set, as a temperature step's point is: the run counts it, and its task
/// keeps the attribution it arrived with, nominal only at the reference.
#[test]
fn a_temperature_family_member_is_a_point_of_the_pvt_set() {
    use rspice_results::provenance::{AnalysisResultFamilyMember, AnalysisResultStepCoordinate};
    let mut family = parts();
    family.tasks = [27.0, 125.0]
        .into_iter()
        .enumerate()
        .map(|(index, temperature)| {
            let mut task = prepared(&format!("tran-{index}"), "Transient", transient_task());
            task.set_family_member(AnalysisResultFamilyMember::StepPoint {
                index,
                coordinate: vec![AnalysisResultStepCoordinate {
                    name: "temp".to_owned(),
                    value: temperature,
                    unit: "°C".to_owned(),
                }],
            });
            task.attribute_temperature_member(temperature, ProcessCorner::TT, 27.0)
                .expect("a finite temperature is attributable");
            task
        })
        .collect();

    let snapshot = PreparedRunSnapshot::new(family).expect("family snapshot");
    assert_eq!(snapshot.metadata().pvt_point_count, 2);
    let temperatures: Vec<f64> = snapshot
        .pvt_points
        .iter()
        .map(|point| point.temperature_celsius)
        .collect();
    assert_eq!(temperatures, [27.0, 125.0]);
    let attributed: Vec<_> = snapshot
        .tasks
        .iter()
        .map(|task| {
            task.pvt_point().map(|point| {
                (
                    point.process().to_owned(),
                    point.temperature_celsius(),
                    point.is_nominal(),
                )
            })
        })
        .collect();
    assert_eq!(
        attributed,
        [
            Some(("TT".to_owned(), 27.0, true)),
            Some(("TT".to_owned(), 125.0, false))
        ]
    );
}

#[test]
fn pvt_point_set_is_ordered_and_deduplicated_across_tasks() {
    let mut swept = parts();
    swept.tasks = vec![
        prepared("op", "DC Operating Point", task()),
        prepared(
            "temperature",
            "Temperature",
            temperature_task(vec![27.0, 85.0, 85.0]),
        ),
    ];

    let snapshot = PreparedRunSnapshot::new(swept).expect("temperature snapshot");
    assert_eq!(snapshot.pvt_points.len(), 2);
    assert_eq!(snapshot.pvt_points[0].temperature_celsius, 27.0);
    assert_eq!(snapshot.pvt_points[1].temperature_celsius, 85.0);
    assert_eq!(snapshot.metadata().pvt_point_count, 2);
    // The run-level set is a deduplicated axis: it is what the operating point
    // is swept along, and 85 C named twice is one condition to solve it at. A
    // declaration is not deduplicated against it, because it solves exactly the
    // points it declared — so the two expanded 85 C solves here are the
    // declaration's own, and the operating point still has two.
    assert_eq!(snapshot.tasks.len(), 6);
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .filter(|task| task.declared_point.is_some())
            .count(),
        3,
        "the temperature declaration solves the three temperatures it named"
    );
}

#[test]
fn pvt_operating_point_dispatches_three_exact_temperatures_and_retains_only_final_report() {
    use rspice_simulation_contract::config::OpConfig;
    use rspice_simulation_contract::config::OpSaveDevice;

    let mut swept = parts();
    swept.executable_netlist =
        "diode\nV1 in 0 0.7\nD1 in 0 DTEST\n.model DTEST D\n.op\n.end\n".to_owned();
    swept.tasks = vec![
        prepared(
            "op",
            "DC Operating Point",
            configured_op_task(OpConfig {
                save_device_op: OpSaveDevice::FinalPointOnly,
                ..OpConfig::default()
            }),
        ),
        prepared(
            "temperature",
            "Temperature",
            temperature_task(vec![-40.0, 27.0, 85.0]),
        ),
    ];

    let snapshot = PreparedRunSnapshot::new(swept).expect("three-point OP snapshot");
    // The temperature declaration expands into its own three operating points,
    // which are a different task's answer to the same axis. This is about the
    // authored operating point, so its points are the ones taken here.
    let op_configs = snapshot
        .tasks
        .iter()
        .filter(|task| task.declared_point.is_none())
        .filter_map(|task| match task.queued_analysis().config.as_ref() {
            Some(AnalysisConfig::DcOp(config)) => Some(config.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(op_configs.len(), 3);
    assert_eq!(
        op_configs
            .iter()
            .map(|config| config.temperature_celsius)
            .collect::<Vec<_>>(),
        vec![-40.0, 27.0, 85.0]
    );

    for (index, config) in op_configs.into_iter().enumerate() {
        assert_eq!(config.run_point.index, index);
        assert_eq!(config.run_point.count, 3);
        let result = crate::engine_bridge::EngineBridge::new()
            .run(
                &AnalysisConfig::DcOp(config),
                "diode\nV1 in 0 0.7\nD1 in 0 DTEST\n.model DTEST D\n.op\n.end\n",
            )
            .expect("exact PVT OP point solves");
        let crate::results::SimulationResult::DcOp(result) = result else {
            panic!("OP result")
        };
        assert_eq!(result.device_report.is_some(), index == 2);
    }
}

#[test]
fn op_plus_ss_corner_has_no_unrequested_reference_point() {
    use rspice_vocabulary::product::ProcessCorner;

    let mut ss_corner = corner_task(vec![ProcessCorner::SS], vec![0.9], vec![125.0], true);
    ss_corner
        .spec_options
        .corner
        .as_mut()
        .expect("corner config")
        .model_bindings = vec![corner_binding(ProcessCorner::SS, "ss.lib", "1e-13")];
    let mut ss_only = parts();
    ss_only.tasks.push(prepared("ss", "SS Corner", ss_corner));

    let snapshot = PreparedRunSnapshot::new(ss_only).expect("SS-only PVT snapshot");
    assert_eq!(snapshot.pvt_points.len(), 1);
    assert_eq!(snapshot.pvt_points[0].process, ProcessCorner::SS);
    assert_eq!(snapshot.pvt_points[0].temperature_celsius, 125.0);
    let config = snapshot.tasks[0]
        .queued_analysis()
        .config
        .as_ref()
        .and_then(|config| match config {
            AnalysisConfig::DcOp(config) => Some(config),
            _ => None,
        })
        .expect("expanded OP config");
    assert_eq!(config.run_point.process, ProcessCorner::SS);
    assert_eq!(config.run_point.count, 1);
}

#[test]
fn process_and_voltage_axes_change_the_authorized_op_execution_contract() {
    use rspice_vocabulary::product::ProcessCorner;

    let mut corner = corner_task(
        vec![ProcessCorner::TT, ProcessCorner::SS],
        vec![1.0, 1.2],
        vec![27.0],
        true,
    );
    corner
        .spec_options
        .corner
        .as_mut()
        .expect("corner config")
        .model_bindings = vec![
        corner_binding(ProcessCorner::TT, "tt.lib", "1e-12"),
        corner_binding(ProcessCorner::SS, "ss.lib", "1e-13"),
    ];
    let mut pvt = parts();
    pvt.executable_netlist = "pvt\nVDD in 0 1\nR1 in 0 1k\n.op\n.end\n".to_owned();
    pvt.tasks.push(prepared("corner", "Corner", corner));
    let snapshot = PreparedRunSnapshot::new(pvt).expect("PVT snapshot");
    assert_eq!(snapshot.pvt_points.len(), 4);
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .filter(|task| task.authored_instance_id == instance_id("op"))
            .filter(|task| { matches!(task.task.config.as_ref(), Some(AnalysisConfig::DcOp(_))) })
            .count(),
        4
    );

    let digest = snapshot.digest();
    let permit = crate::execution::permit::ExecutionPermitIssuer::default()
        .issue(digest)
        .expect("permit");
    let proof = permit.consume(digest, digest).expect("consume permit");
    let dispatch = snapshot.authorize_dispatch(proof).expect("authorize PVT");
    let mut seen_contracts = HashSet::new();
    let mut seen_process_sources = HashMap::new();
    let mut seen_supplies = HashSet::new();
    for task in dispatch.into_tasks().into_iter().take(4) {
        assert_eq!(task.authored_instance_id(), instance_id("op"));
        let config_digest = task.config_digest();
        let resolved = task
            .resolve_dependency_artifacts(&HashMap::new())
            .expect("OP has no typed dependencies");
        let parts = resolved.into_runner_parts();
        let (queued, source) = (parts.task, parts.executable_netlist);
        let Some(AnalysisConfig::DcOp(config)) = queued.config else {
            panic!("OP config")
        };
        seen_contracts.insert(config_digest);
        seen_supplies.insert(config.run_point.supply_voltage.unwrap().to_bits());
        seen_process_sources
            .entry(config.run_point.process)
            .or_insert_with(|| source.to_string());
        let result = crate::engine_bridge::EngineBridge::new()
            .run(&AnalysisConfig::DcOp(config.clone()), &source)
            .expect("corner OP solve");
        let supply_voltage = result.measurement("V(in)").expect("supply node");
        let crate::results::SimulationResult::DcOp(_) = result else {
            panic!("OP result")
        };
        assert!((supply_voltage - config.run_point.supply_voltage.unwrap()).abs() <= 1.0e-10);
    }
    assert_eq!(seen_contracts.len(), 4);
    assert_eq!(seen_supplies.len(), 2);
    assert!(seen_process_sources[&ProcessCorner::TT].contains("tt.lib"));
    assert!(seen_process_sources[&ProcessCorner::SS].contains("ss.lib"));
    assert_ne!(
        seen_process_sources[&ProcessCorner::TT],
        seen_process_sources[&ProcessCorner::SS]
    );
}

#[test]
fn downstream_ordering_dependency_targets_the_final_expanded_op_point() {
    let mut graph = parts();
    let original_op = instance_id("op");
    graph.tasks = vec![
        prepared("op", "DC Operating Point", task()),
        prepared(
            "temperature",
            "Temperature",
            temperature_task(vec![-40.0, 85.0]),
        ),
        prepared_with(
            "tran",
            ObjectRevision::INITIAL,
            vec![original_op],
            "Transient",
            transient_task(),
        ),
    ];

    let snapshot = PreparedRunSnapshot::new(graph).expect("expanded dependency graph");
    // The temperature declaration expands into operating points of its own.
    // The dependency under test is the authored one's, so its points are the
    // ones taken here.
    let op_tasks = snapshot
        .tasks
        .iter()
        .filter(|task| task.declared_point.is_none())
        .filter(|task| matches!(task.task.config.as_ref(), Some(AnalysisConfig::DcOp(_))))
        .collect::<Vec<_>>();
    assert_eq!(op_tasks.len(), 2);
    assert_eq!(op_tasks[1].dependencies(), &[op_tasks[0].instance_id()]);
    let transient = snapshot
        .tasks
        .iter()
        .find(|task| matches!(task.task.spec, AnalysisSpec::Transient { .. }))
        .expect("transient task");
    assert_eq!(transient.dependencies(), &[op_tasks[1].instance_id()]);
}

#[test]
fn identical_coordinates_with_different_model_contracts_do_not_deduplicate() {
    use rspice_vocabulary::product::ProcessCorner;

    let corner_with = |label: &str, saturation_current: &str| {
        let mut corner = corner_task(vec![ProcessCorner::TT], vec![1.0], vec![27.0], true);
        corner
            .spec_options
            .corner
            .as_mut()
            .expect("corner config")
            .model_bindings = vec![corner_binding(ProcessCorner::TT, label, saturation_current)];
        corner
    };
    let mut ambiguous_coordinates = parts();
    ambiguous_coordinates.tasks.push(prepared(
        "corner-a",
        "Corner A",
        corner_with("a.lib", "1e-12"),
    ));
    ambiguous_coordinates.tasks.push(prepared(
        "corner-b",
        "Corner B",
        corner_with("b.lib", "2e-12"),
    ));

    let snapshot = PreparedRunSnapshot::new(ambiguous_coordinates)
        .expect("distinct source contracts remain distinct points");
    assert_eq!(snapshot.pvt_points.len(), 2);
    let op_sources = snapshot
        .tasks
        .iter()
        .filter(|task| task.authored_instance_id == instance_id("op"))
        .filter_map(|task| {
            matches!(task.task.config.as_ref(), Some(AnalysisConfig::DcOp(_)))
                .then(|| task.executable_netlist_override.as_deref())
                .flatten()
        })
        .collect::<Vec<_>>();
    assert_eq!(op_sources.len(), 2);
    assert_ne!(op_sources[0], op_sources[1]);
}

#[test]
fn pvt_change_changes_snapshot_identity_without_revision_change() {
    let first = PreparedRunSnapshot::new(parts()).expect("reference snapshot");
    let mut changed = parts();
    changed.reference_temperature_celsius = 125.0;
    let changed = PreparedRunSnapshot::new(changed).expect("changed PVT snapshot");
    assert_ne!(first.digest(), changed.digest());
}

#[test]
fn frozen_specification_changes_snapshot_identity_and_reaches_run_receipt() {
    let reference = PreparedRunSnapshot::new(parts()).expect("reference snapshot");
    let mut specified = parts();
    specified.specifications = vec![
        rspice_results::specification::PreparedSpecification::new(
            rspice_results::specification::SpecEntry {
                measurement: "gain".to_owned(),
                expression: "param='gain'".to_owned(),
                min: Some(10.0),
                max: Some(20.0),
                unit: "dB".to_owned(),
                scope: rspice_results::specification::SpecPointScope::AllPoints,
            },
        )
        .expect("valid prepared specification"),
    ];
    let specified = PreparedRunSnapshot::new(specified).expect("specified snapshot");
    assert_ne!(reference.digest(), specified.digest());

    let digest = specified.digest();
    let issuer = crate::execution::permit::ExecutionPermitIssuer::default();
    let proof = issuer
        .issue(digest)
        .expect("issue permit")
        .consume(digest, digest)
        .expect("consume permit");
    let dispatch = specified
        .authorize_dispatch(proof)
        .expect("authorize specified snapshot");
    let receipt = dispatch
        .prepared_run_receipt(AnalysisResultSourceDomain::SimulationPlan)
        .expect("run receipt");
    assert_eq!(receipt.specifications().len(), 1);
    assert_eq!(receipt.specifications()[0].entry().measurement, "gain");
    assert_eq!(receipt.specifications()[0].entry().min, Some(10.0));
}

#[test]
fn governed_specification_metadata_and_policy_are_authenticated() {
    let projection = rspice_results::specification::SpecEntry {
        measurement: "gain".to_owned(),
        expression: "param='gain'".to_owned(),
        min: Some(10.0),
        max: Some(20.0),
        unit: "dB".to_owned(),
        scope: rspice_results::specification::SpecPointScope::AllPoints,
    };
    let mut blocking_parts = parts();
    let plan_id = blocking_parts
        .simulation_plan_id
        .expect("fixture is plan-owned");
    let blocking_definition = rspice_results::specification::SpecificationDefinition::from_legacy(
        plan_id,
        0,
        &projection,
    );
    blocking_parts.specifications = vec![
        rspice_results::specification::PreparedSpecification::from_definition(
            blocking_definition.clone(),
        )
        .expect("valid governed specification"),
    ];
    let blocking = PreparedRunSnapshot::new(blocking_parts).expect("blocking snapshot");

    let mut review_definition = blocking_definition;
    review_definition.role = rspice_results::specification::SpecificationRole::Review;
    review_definition.requirement_name = "Gain review target".to_owned();
    let mut review_parts = parts();
    review_parts.specifications = vec![
        rspice_results::specification::PreparedSpecification::from_definition(
            review_definition.clone(),
        )
        .expect("valid governed review specification"),
    ];
    let review = PreparedRunSnapshot::new(review_parts).expect("review snapshot");
    assert_ne!(blocking.digest(), review.digest());

    let mut policy_parts = parts();
    policy_parts.specifications = vec![
        rspice_results::specification::PreparedSpecification::from_definition(review_definition)
            .expect("valid governed policy specification"),
    ];
    policy_parts.specification_policy =
        rspice_results::specification::PreparedSpecificationPolicy::new(
            rspice_results::specification::SpecificationPolicy {
                monte_carlo:
                    rspice_results::specification::MonteCarloSpecificationGate::YieldAtLeast {
                        percent: 99.0,
                    },
                ..rspice_results::specification::SpecificationPolicy::default()
            },
        )
        .expect("valid governed specification policy");
    let governed = PreparedRunSnapshot::new(policy_parts).expect("governed snapshot");
    assert_ne!(review.digest(), governed.digest());

    let digest = governed.digest();
    let proof = crate::execution::permit::ExecutionPermitIssuer::default()
        .issue(digest)
        .expect("issue permit")
        .consume(digest, digest)
        .expect("consume permit");
    let receipt = governed
        .authorize_dispatch(proof)
        .expect("authorize governed snapshot")
        .prepared_run_receipt(AnalysisResultSourceDomain::SimulationPlan)
        .expect("governed run receipt");
    assert_eq!(
        receipt.specifications()[0]
            .definition()
            .expect("definition reaches receipt")
            .role,
        rspice_results::specification::SpecificationRole::Review
    );
    assert!(matches!(
        receipt.specification_policy().policy().monte_carlo,
        rspice_results::specification::MonteCarloSpecificationGate::YieldAtLeast { percent }
            if percent.to_bits() == 99.0_f64.to_bits()
    ));
}

#[test]
fn authorized_tasks_own_the_exact_snapshot_netlist_after_permit_consumption() {
    let snapshot = PreparedRunSnapshot::new(parts()).expect("prepared snapshot");
    let digest = snapshot.digest();
    let issuer = crate::execution::permit::ExecutionPermitIssuer::default();
    let permit = issuer.issue(digest).expect("issue permit");
    let proof = permit
        .consume(digest, digest)
        .expect("consume exact permit");
    let dispatch = snapshot
        .authorize_dispatch(proof)
        .expect("authorize exact snapshot");

    assert_eq!(dispatch.executable_netlist(), "deck\n.op\n.end\n");
    assert_eq!(dispatch.task_count(), 1);
    let mut tasks = dispatch.into_tasks();
    let authorized = tasks.pop_front().expect("authorized task");
    assert_eq!(authorized.snapshot_digest(), digest);
    assert_eq!(authorized.instance_id(), instance_id("op"));
    assert_eq!(authorized.source_revision(), ObjectRevision::INITIAL);
    assert!(authorized.dependencies().is_empty());
    assert_eq!(authorized.label(), "DC Operating Point");
    assert_eq!(authorized.config_digest(), parts().tasks[0].config_digest());
    let resolved = authorized
        .resolve_dependency_artifacts(&HashMap::new())
        .expect("artifact-free task resolves");
    let parts = resolved.into_runner_parts();
    assert_eq!(&*parts.executable_netlist, "deck\n.op\n.end\n");
    assert!(parts.project_veriloga_runtimes.is_empty());
    parts
        .dependencies
        .validate_for_config()
        .expect("OP has no typed dependencies");
    assert!(tasks.is_empty());
}

#[test]
fn authorization_preserves_exact_task_graph_and_source_revision() {
    let revision = ObjectRevision::new(7).expect("revision seven");
    let mut frozen = parts();
    frozen.tasks[0] = prepared_with("op", revision, Vec::new(), "DC Operating Point", task());
    frozen.tasks.push(prepared_with(
        "tran",
        revision,
        vec![instance_id("op")],
        "Transient",
        transient_task(),
    ));
    let snapshot = PreparedRunSnapshot::new(frozen).expect("prepared graph");
    let digest = snapshot.digest();
    let issuer = crate::execution::permit::ExecutionPermitIssuer::default();
    let proof = issuer
        .issue(digest)
        .expect("issue permit")
        .consume(digest, digest)
        .expect("consume permit");
    let dispatch = snapshot.authorize_dispatch(proof).expect("authorize graph");
    let tasks = dispatch.tasks().collect::<Vec<_>>();

    assert_eq!(tasks[0].instance_id(), instance_id("op"));
    assert!(tasks[0].dependencies().is_empty());
    assert_eq!(tasks[1].instance_id(), instance_id("tran"));
    assert_eq!(tasks[1].dependencies(), &[instance_id("op")]);
    assert_eq!(tasks[1].source_revision(), revision);
    assert_eq!(tasks[1].snapshot_digest(), digest);
}

#[test]
fn snapshot_rejects_digest_that_does_not_match_actual_task() {
    let mut mismatched = parts();
    mismatched.tasks[0].config_digest = ContentDigest::from_bytes([0xff; 32]);
    let error = PreparedRunSnapshot::new(mismatched)
        .expect_err("digest cannot authenticate a different task");
    assert_eq!(error.stage(), PreparationStage::AnalysisPlan);
    assert!(error.message().contains("actual dispatch payload"));
}

#[test]
fn pvt_plan_capacity_check_handles_overflow_and_limit() {
    let error = ensure_pvt_point_capacity(9, 2, 10).expect_err("eleven runs exceed ten");
    assert_eq!(error.stage(), PreparationStage::AnalysisPlan);
    assert!(error.message().contains("11 runs"));

    let overflow = ensure_pvt_point_capacity(usize::MAX, 1, usize::MAX - 1)
        .expect_err("overflow must fail closed");
    assert!(overflow.message().contains(&usize::MAX.to_string()));
}

/// A per-analysis solver override only exists if the bytes the engine parses
/// carry it. This walks the whole seam: the record reaches the task's own deck
/// as a second options card, that card wins over the one already in the deck,
/// and the two tasks do not share a configuration identity.
#[test]
fn an_authored_iteration_budget_reaches_the_task_deck_and_changes_its_identity() {
    use rspice_simulation_contract::analysis_kind::AnalysisKind;
    use rspice_simulation_contract::numeric_override::AnalysisNumericOverride;
    use rspice_simulation_contract::numeric_override::NumericOverrideOption;

    const DECK: &str = "override deck\n\
         V1 in 0 1\n\
         R1 in 0 1k\n\
         .options ITL1=40\n\
         .tran 1n 1u\n\
         .end\n";

    let deck_parts = |task| {
        let mut parts = parts();
        parts.executable_netlist = DECK.to_owned();
        parts.tasks = vec![prepared("tran", "Transient", task)];
        parts
    };

    let mut record = AnalysisNumericOverride::default();
    record
        .set_for_instance(
            AnalysisKind::Transient,
            rspice_simulation_contract::numeric_override::SolverOwnership::NONE,
            NumericOverrideOption::Itl1,
            "321",
        )
        .expect("a transient may carry its own Newton budget");
    let mut authored_task = transient_task();
    authored_task.numeric_override = Some(record);

    let inheriting = PreparedRunSnapshot::new(deck_parts(transient_task()))
        .expect("an inheriting transient prepares");
    let authored = PreparedRunSnapshot::new(deck_parts(authored_task))
        .expect("an authored transient prepares");

    assert!(
        inheriting.tasks[0].executable_netlist_override.is_none(),
        "an analysis that states nothing must leave its deck alone"
    );
    assert_ne!(
        inheriting.tasks[0].config_digest, authored.tasks[0].config_digest,
        "two tasks that run different numerics cannot share one configuration identity"
    );

    let deck = authored.tasks[0]
        .executable_netlist_override
        .as_deref()
        .expect("the authored budget rewrote this task's deck");
    assert_eq!(
        deck.matches(".OPTIONS").count() + deck.matches(".options").count(),
        2,
        "the authored card must join the deck's own, not replace it:\n{deck}"
    );
    assert!(
        deck.find("ITL1=321")
            .is_some_and(|authored| deck.find(".end").is_some_and(|end| authored < end)),
        "a card after the terminal .end is never read:\n{deck}"
    );

    let parsed = rspice_core::netlist::parse_netlist(deck).expect("the spliced deck still parses");
    assert_eq!(
        parsed.options.itl1,
        Some(321),
        "the later options card must win per key, or the override resolves to the deck's value"
    );
}

/// The same seam, walked once for every option the catalog knows.
///
/// The test above pins the mechanism on one option in full detail. This one
/// pins that no option is *outside* the mechanism: an option that emitted
/// nothing, emitted onto a card the parser never reads, or emitted a key that
/// left the task's identity unchanged would be a bound the studio reports and
/// the engine never sees. It is the per-analysis half of the same discipline
/// `numeric_override::tests` applies to the resolved configuration.
#[test]
fn every_authored_option_reaches_its_task_deck_and_changes_its_identity() {
    use rspice_simulation_contract::analysis_kind::AnalysisKind;
    use rspice_simulation_contract::numeric_override::AnalysisNumericOverride;
    use rspice_simulation_contract::numeric_override::NumericOverrideOption;

    const DECK: &str = "override deck\n\
         V1 in 0 1\n\
         R1 in 0 1k\n\
         .tran 1n 1u\n\
         .end\n";

    let deck_parts = |task| {
        let mut parts = parts();
        parts.executable_netlist = DECK.to_owned();
        parts.tasks = vec![prepared("tran", "Transient", task)];
        parts
    };

    let inheriting = PreparedRunSnapshot::new(deck_parts(transient_task()))
        .expect("an inheriting transient prepares");
    assert!(
        inheriting.tasks[0].executable_netlist_override.is_none(),
        "an analysis that states nothing must leave its deck alone"
    );
    let baseline_digest = inheriting.tasks[0].config_digest;

    // Several candidates per option, because one value cannot be known to
    // differ from the engine's default for every option: `GMINSTEPPING=on`
    // is already the default, so a single-candidate probe would report a live
    // option as dead. An option passes on any candidate that moves the solve.
    let candidates_for = |option: NumericOverrideOption| -> Vec<&'static str> {
        use rspice_simulation_contract::numeric_override::OverrideValueKind as K;
        match option.value_kind() {
            K::PositiveReal | K::NonNegativeReal => vec!["3.25e-7", "1.5e-3"],
            K::IterationCount => vec!["37", "211"],
            K::Flag => vec!["off", "on"],
            K::Method => vec!["GEAR2", "EULER"],
            K::Damping => vec!["BANKROSE", "COMBINED"],
            K::Solver => vec!["KLU", "FAER"],
            K::TimeDomainMode => vec!["Transient-assisted", "DC operating point"],
            K::TimeList => vec!["137u 651u", "1u 2u 3u"],
        }
    };

    // What a deck reaches, both ways the catalog admits an option: onto a
    // resolved `SimulationConfig` field, or onto the parsed option record the
    // engine reads directly. The output schedule takes the second route and no
    // resolver arm exists for it, so comparing the resolved configuration
    // alone would report a live control as dead.
    let reach_of = |deck: &str| -> String {
        let parsed = rspice_core::netlist::parse_netlist(deck)
            .unwrap_or_else(|error| panic!("the deck must parse: {error}\n{deck}"));
        let resolved = rspice_core::resolve_simulation_config(
            &rspice_core::engine::SimulationConfig::default(),
            Some(&parsed.options),
            &rspice_core::SimulationConfigOverrides::default(),
        );
        format!("{resolved:?}\n{:?}", parsed.options)
    };
    let inherited = reach_of(DECK);

    for option in NumericOverrideOption::applicable_to_instance(
        AnalysisKind::Transient,
        rspice_simulation_contract::numeric_override::SolverOwnership::NONE,
    ) {
        let mut moved = false;
        for authored in candidates_for(option) {
            let mut record = AnalysisNumericOverride::default();
            record
                .set_for_instance(
                    AnalysisKind::Transient,
                    rspice_simulation_contract::numeric_override::SolverOwnership::NONE,
                    option,
                    authored,
                )
                .unwrap_or_else(|error| {
                    panic!("{} is authorable on a transient: {error}", option.key())
                });
            let mut task = transient_task();
            task.numeric_override = Some(record);

            let snapshot = PreparedRunSnapshot::new(deck_parts(task)).unwrap_or_else(|error| {
                panic!("a transient authoring {} prepares: {error:?}", option.key())
            });

            assert_ne!(
                snapshot.tasks[0].config_digest,
                baseline_digest,
                "{} runs a different solve and must not share the inheriting task's identity",
                option.key()
            );

            let deck = snapshot.tasks[0]
                .executable_netlist_override
                .as_deref()
                .unwrap_or_else(|| panic!("{} must rewrite this task's deck", option.key()));
            assert!(
                deck.find(".OPTIONS")
                    .is_some_and(|card| deck.find(".end").is_some_and(|end| card < end)),
                "{}'s card must precede the terminal .end, which ends the deck:\n{deck}",
                option.key()
            );

            if reach_of(deck) != inherited {
                moved = true;
                break;
            }
        }
        assert!(
            moved,
            "{} was spliced into the deck and changed nothing the engine resolves",
            option.key()
        );
    }
}

/// Attribution is what lets a specification be a claim about one corner, so it
/// has to be exact in both directions: an expanded point names the point it
/// solved, and a task that runs once for the whole space names nothing. A
/// fabricated nominal on the second kind would let a scoped limit pass on
/// evidence that never belonged to a point.
#[test]
fn expanded_op_points_are_attributed_and_an_unexpanded_task_is_not() {
    let mut swept = parts();
    swept.executable_netlist =
        "diode\nV1 in 0 0.7\nD1 in 0 DTEST\n.model DTEST D\n.op\n.end\n".to_owned();
    swept.tasks = vec![
        prepared("op", "DC Operating Point", task()),
        prepared(
            "temperature",
            "Temperature",
            temperature_task(vec![-40.0, 27.0, 85.0]),
        ),
        prepared("tran", "Transient", transient_task()),
    ];

    let snapshot = PreparedRunSnapshot::new(swept).expect("three-point OP snapshot");
    let attributed: Vec<(String, f64, bool)> = snapshot
        .tasks
        .iter()
        .filter_map(|task| task.pvt_point())
        .map(|point| {
            (
                point.process().to_owned(),
                point.temperature_celsius(),
                point.is_nominal(),
            )
        })
        .collect();

    assert_eq!(
        attributed,
        vec![
            // The operating point swept along the run-level axis.
            ("TT".to_owned(), -40.0, false),
            ("TT".to_owned(), 27.0, true),
            ("TT".to_owned(), 85.0, false),
            // The temperature declaration's own points, which solve the same
            // three conditions on their own tasks.
            ("TT".to_owned(), -40.0, false),
            ("TT".to_owned(), 27.0, true),
            ("TT".to_owned(), 85.0, false),
        ],
        "each expanded point names its own process and temperature, and only the \
         reference temperature is the run's nominal point"
    );
    assert_eq!(
        snapshot
            .tasks
            .iter()
            .filter(|task| task.pvt_point().is_none())
            .count(),
        2,
        "the temperature declaration and the transient run once for the whole space"
    );
    for point in snapshot.tasks.iter().filter_map(PreparedTask::pvt_point) {
        assert_eq!(
            point.supply_voltage(),
            None,
            "a temperature-only axis leaves the deck's own supply standing"
        );
        assert_eq!(
            point.corner_contract(),
            None,
            "a temperature-only axis has no corner contract to name"
        );
    }
}

/// A supply axis makes exactly one point nominal — the reference process at
/// the reference temperature and the contract's nominal supply — so a limit
/// scoped to nominal cannot be answered by a derated point.
#[test]
fn a_corner_axis_marks_exactly_one_point_nominal_and_names_its_contract() {
    use rspice_vocabulary::product::ProcessCorner;

    let mut corner = corner_task(
        vec![ProcessCorner::TT, ProcessCorner::SS],
        vec![1.0, 1.2],
        vec![27.0],
        true,
    );
    corner
        .spec_options
        .corner
        .as_mut()
        .expect("corner config")
        .model_bindings = vec![
        corner_binding(ProcessCorner::TT, "tt.lib", "1e-12"),
        corner_binding(ProcessCorner::SS, "ss.lib", "1e-13"),
    ];
    let mut pvt = parts();
    pvt.executable_netlist = "pvt\nVDD in 0 1\nR1 in 0 1k\n.op\n.end\n".to_owned();
    pvt.tasks.push(prepared("corner", "Corner", corner));

    let snapshot = PreparedRunSnapshot::new(pvt).expect("PVT snapshot");
    // Scoped to the operating point that was expanded over the axis. The
    // corner declaration expands over the same four points in its own right,
    // and its attribution is asserted where that expansion is the subject.
    let points: Vec<_> = snapshot
        .tasks
        .iter()
        .filter(|task| task.authored_instance_id == instance_id("op"))
        .filter_map(PreparedTask::pvt_point)
        .collect();

    assert_eq!(points.len(), 4);
    let nominal: Vec<_> = points.iter().filter(|point| point.is_nominal()).collect();
    assert_eq!(nominal.len(), 1);
    assert_eq!(nominal[0].process(), "TT");
    assert_eq!(nominal[0].supply_voltage(), Some(1.0));
    assert_eq!(nominal[0].temperature_celsius(), 27.0);
    assert!(
        points.iter().all(|point| point.corner_contract().is_some()),
        "a corner axis binds process models through a contract, and the point names it"
    );
    assert_eq!(
        points
            .iter()
            .filter(|point| point.process() == "SS")
            .count(),
        2
    );
}

/// The deck a corner run's base analysis is declared against, with a `.MEAS`
/// statement so the retained result carries more than waveforms.
const CORNER_EVIDENCE_DECK: &str = "corner evidence\n\
     VDD vdd 0 DC 1.8\n\
     R1 vdd out 1k\n\
     R2 out 0 1k\n\
     C1 out 0 1p\n\
     .tran 1n 100n\n\
     .meas tran vout FIND V(out) AT=100n\n\
     .end\n";

/// A two-point transient corner declaration with a real supply and process
/// axis, paired diagonally so the nominal point and one derated point are the
/// whole space.
fn transient_corner_task() -> QueuedAnalysis {
    use crate::sweeps::{CornerBaseMode, CornerRunConfig};
    use rspice_vocabulary::product::ProcessCorner;

    QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::Corner,
        config: None,
        spec_options: SpecExecutionOptions {
            corner: Some(CornerRunConfig {
                process_corners: vec![ProcessCorner::TT, ProcessCorner::SS],
                voltages: vec![1.8, 1.62],
                supply_source_names: vec!["VDD".to_owned()],
                temperatures_c: vec![27.0, 125.0],
                full_matrix: false,
                nominal_voltage: Some(1.8),
                base_mode: CornerBaseMode::Transient {
                    stop_time: 100.0e-9,
                    step_time: 1.0e-9,
                },
                model_bindings: vec![
                    corner_binding(ProcessCorner::TT, "tt.lib", "1e-12"),
                    corner_binding(ProcessCorner::SS, "ss.lib", "1e-13"),
                ],
                points: Vec::new(),
            }),
            ..SpecExecutionOptions::default()
        },
        analysis_line: ".corner".to_owned(),
    }
}

fn transient_corner_parts() -> SnapshotParts {
    let mut corner_run = parts();
    corner_run.executable_netlist = CORNER_EVIDENCE_DECK.to_owned();
    corner_run.tasks = vec![prepared("corner", "Corner", transient_corner_task())];
    corner_run
}

#[test]
fn pvt_base_transient_window_reaches_each_point_and_its_displayed_card() {
    use crate::sweeps::CornerBaseMode;
    let mode = CornerBaseMode::TransientWindow {
        stop_time: 100e-9,
        step_time: 1e-9,
        start_time: 20e-9,
        max_timestep: Some(0.5e-9),
        uic: true,
    };
    for temperature in [false, true] {
        let mut input = transient_corner_parts();
        let mut declaration = if temperature {
            temperature_task(vec![27.0, 125.0])
        } else {
            transient_corner_task()
        };
        if temperature {
            declaration.spec_options.temp.as_mut().unwrap().base_mode = mode.clone();
        } else {
            declaration.spec_options.corner.as_mut().unwrap().base_mode = mode.clone();
        }
        input.tasks = vec![prepared("pvt", "PVT transient", declaration)];
        let snapshot = PreparedRunSnapshot::new(input).unwrap();
        let points: Vec<_> = snapshot
            .tasks
            .iter()
            .filter(|task| task.declared_point.is_some())
            .collect();
        assert_eq!(points.len(), 2);
        for task in points {
            assert!(matches!(task.task.spec,
                AnalysisSpec::Transient { stop_time, step_time, start_time, max_timestep, uic }
                if stop_time == 100e-9 && step_time == 1e-9 && start_time == 20e-9
                    && max_timestep == Some(0.5e-9) && uic));
            let deck = format!("PVT card\n{}\n.end\n", task.task.analysis_line);
            let parsed = rspice_core::Netlist::parse(&deck).unwrap();
            assert!(matches!(parsed.analyses.as_slice(),
                [rspice_core::netlist::AnalysisCommand::Tran { step, stop, start, max_step, uic }]
                if *step == 1e-9 && *stop == 100e-9 && *start == Some(20e-9)
                    && *max_step == Some(0.5e-9) && *uic));
        }
    }
}

/// A corner run's base analysis is the thing declared over the points, so each
/// point has to become a task of that analysis kind. Until it did, a corner
/// transient produced one scalar per node and no `.MEAS` result at all.
#[test]
fn a_transient_corner_run_expands_into_one_task_per_declared_point() {
    let snapshot =
        PreparedRunSnapshot::new(transient_corner_parts()).expect("transient corner snapshot");

    let point_tasks: Vec<_> = snapshot
        .tasks
        .iter()
        .filter(|task| task.pvt_point().is_some())
        .collect();
    assert_eq!(point_tasks.len(), 2);
    assert!(
        point_tasks
            .iter()
            .all(|task| matches!(task.task.spec, AnalysisSpec::Transient { .. })),
        "the corner's base analysis is what each point runs"
    );
    assert!(
        point_tasks.iter().all(|task| task.task.config.is_none()),
        "a point task keeps the corner contract on its request so the supply \
         corner reaches the elaborated circuit"
    );

    let attributed: Vec<_> = point_tasks
        .iter()
        .filter_map(|task| task.pvt_point())
        .map(|point| {
            (
                point.process().to_owned(),
                point.supply_voltage(),
                point.temperature_celsius(),
                point.is_nominal(),
            )
        })
        .collect();
    assert_eq!(
        attributed,
        vec![
            ("TT".to_owned(), Some(1.8), 27.0, true),
            ("SS".to_owned(), Some(1.62), 125.0, false),
        ]
    );

    for (task, expected_temperature) in point_tasks.iter().zip([27.0, 125.0]) {
        let deck = task
            .executable_netlist_override
            .as_deref()
            .expect("a point task always writes its own deck");
        let parsed = rspice_core::Netlist::parse(deck).expect("point deck parses");
        assert_eq!(
            parsed.options.temp,
            Some(expected_temperature),
            "the point's temperature is stated by its own deck"
        );
        assert!(
            deck.contains("IS=1e-12") || deck.contains("IS=1e-13"),
            "the point's deck carries the process models its corner binds"
        );
    }

    // The declaration keeps its own task and its own identity, but it is no
    // longer a solve: it comes last, after the two points, and its turn
    // assembles the family from them.
    assert_eq!(snapshot.tasks.len(), point_tasks.len() + 1);
    let unexpanded = prepared("corner", "Corner", transient_corner_task());
    assert!(
        point_tasks
            .iter()
            .all(|task| task.authored_instance_id == unexpanded.instance_id
                && task.instance_id != unexpanded.instance_id),
        "a point carries the declaration's authorship without taking its identity"
    );
    let assembly = snapshot.tasks.last().expect("the declaration is retained");
    assert_eq!(assembly.instance_id, unexpanded.instance_id);
    assert_eq!(assembly.config_digest, unexpanded.config_digest);
    assert!(matches!(assembly.task.spec, AnalysisSpec::Corner));
    assert_eq!(assembly.executable_netlist_override, None);
}

/// The declaration produces no execution artifact, so anything ordered after it
/// binds to the last *point* — the task whose completion means the declared
/// space has been solved — and not to the assembly that follows it.
#[test]
fn an_analysis_ordered_after_a_corner_run_waits_for_its_last_point() {
    let mut dependent_run = transient_corner_parts();
    dependent_run.tasks.push(prepared_with(
        "after-corner",
        ObjectRevision::INITIAL,
        vec![instance_id("corner")],
        "Transient",
        transient_task(),
    ));

    let snapshot = PreparedRunSnapshot::new(dependent_run).expect("dependent corner snapshot");

    let last_point = snapshot
        .tasks
        .iter()
        .rfind(|task| task.declared_point.is_some())
        .expect("the corner expanded into points");
    let dependent = snapshot
        .tasks
        .iter()
        .find(|task| task.instance_id == instance_id("after-corner"))
        .expect("the dependent keeps its own identity");
    assert_eq!(dependent.dependencies, vec![last_point.instance_id]);
    assert_ne!(
        last_point.instance_id,
        instance_id("corner"),
        "the declaration's own identity is no longer dispatchable"
    );
}

/// A point's configuration digest is its identity as a payload. Two points of
/// one contract must never share it — a filtered space and a full expansion
/// already collide on their axes — and preparing the same declaration twice
/// must land on the same digests or a retained result could never be matched
/// back to the point that produced it.
#[test]
fn every_corner_point_earns_its_own_reproducible_configuration_digest() {
    let first = PreparedRunSnapshot::new(transient_corner_parts()).expect("first preparation");
    let second = PreparedRunSnapshot::new(transient_corner_parts()).expect("second preparation");

    let digests = |snapshot: &PreparedRunSnapshot| {
        snapshot
            .tasks
            .iter()
            .filter(|task| task.pvt_point().is_some())
            .map(|task| (task.instance_id, task.config_digest))
            .collect::<Vec<_>>()
    };

    let first_digests = digests(&first);
    assert_eq!(first_digests.len(), 2);
    assert_ne!(
        first_digests[0].1, first_digests[1].1,
        "two points of one contract are two payloads"
    );
    assert_ne!(first_digests[0].0, first_digests[1].0);
    assert_eq!(
        first_digests,
        digests(&second),
        "the same declaration prepares to the same point identities and digests"
    );
}

#[test]
fn execution_resource_policy_is_authenticated_and_reaches_dispatch() {
    let baseline = PreparedRunSnapshot::new(parts()).unwrap();
    let wire = serde_json::to_value(baseline.execution_limits()).unwrap();
    // Discover every field from the contract so a newly added limit cannot be
    // transported while accidentally remaining outside snapshot identity.
    for (name, value) in wire.as_object().unwrap() {
        let mut changed = wire.clone();
        changed[name] = serde_json::json!(value.as_u64().unwrap() - 1);
        let mut input = parts();
        input.execution_limits = serde_json::from_value(changed).unwrap();
        assert_ne!(
            baseline.digest(),
            PreparedRunSnapshot::new(input).unwrap().digest(),
            "resource policy field {name} must be authenticated"
        );
    }
    let mut input = parts();
    input.execution_limits.max_matrix_unknowns = 7;
    let expected = input.execution_limits;
    let snapshot = PreparedRunSnapshot::new(input).unwrap();
    assert_ne!(baseline.digest(), snapshot.digest());
    assert_eq!(snapshot.execution_limits(), expected);
    let dispatch = crate::execution::PreparedRunAuthorization::default()
        .authorize_campaign_member(snapshot)
        .unwrap();
    let task = dispatch
        .into_tasks()
        .pop_front()
        .unwrap()
        .resolve_dependency_artifacts(&HashMap::new())
        .unwrap();
    let actual = task.into_runner_parts().execution_limits;
    assert_eq!(actual, expected);
}
