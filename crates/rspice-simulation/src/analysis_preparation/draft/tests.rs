//! Portable authored controls reach the exact engine request and retained result.

use crate::analysis_preparation::{AnalysisInputs, analysis_draft_spec};
use crate::preparation::QueuedAnalysis;
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::run::SimulationRun;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;

fn spec_for_draft(draft: &AnalysisDraft) -> Result<AnalysisSpec, String> {
    let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
        sim_setup: &Default::default(),
        schematic: &Default::default(),
        testbench: &Default::default(),
        selected_components: &Default::default(),
        selection_occurrence: None,
        runs: &[],
        active_run: None,
        project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
        plan_payloads: &[],
    };
    analysis_draft_spec(&inputs, draft)
}

#[test]
fn studio_ac_data_authored_columns_and_netlist_tables_reach_results() {
    use crate::results::SimulationResult;
    use rspice_simulation_contract::config::AcDataTableOptions;
    use rspice_simulation_contract::worker_spec::WorkerAnalysisSpec;
    use rspice_simulation_contract::{analysis_draft::AnalysisDraft, drafts::AcDataDraft};

    let mut draft = AcDataDraft {
        table_name: "points:1".into(),
        frequencies: "1k, 0, 1k".into(),
        ..Default::default()
    };
    for (name, values) in [("load", "1k, 2k, 500"), ("R1:R", "1k, 1k, 2k")] {
        draft.parameter_columns.push(Default::default());
        let column = draft.parameter_columns.last_mut().unwrap();
        column.name = name.into();
        column.values = values.into();
    }
    let spec_for = |draft: &AcDataDraft| {
        let json = serde_json::to_value(draft).unwrap();
        let restored: AcDataDraft = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&restored).unwrap(), json);
        let spec = spec_for_draft(&AnalysisDraft::AcData(restored)).unwrap();
        spec.validate().unwrap();
        let worker = WorkerAnalysisSpec::from(&spec);
        let worker: WorkerAnalysisSpec =
            serde_json::from_value(serde_json::to_value(worker).unwrap()).unwrap();
        assert_eq!(AnalysisSpec::from(worker), spec);
        spec
    };
    for name in ["2026-study", "bad name", "500", "pts+tail", "$pts"] {
        let mut invalid = draft.clone();
        invalid.table_name = name.into();
        assert!(invalid.to_config().is_err(), "accepted table name {name}");
    }
    let authored = spec_for(&draft);
    let cards = crate::analysis_preparation::build_ac_data_command(&authored).unwrap();
    let source = format!(
        "AC row controls\n.param load=900\nV1 in 0 AC 1\nR1 in out 900\nR2 out 0 {{load}}\n{cards}\n.end\n"
    );
    for from_netlist in [false, true] {
        let mut selected = draft.clone();
        selected.from_netlist = from_netlist;
        if from_netlist {
            selected.frequencies = "unfinished frequency".into();
            selected.parameter_columns[0].values = "unfinished value".into();
        }
        let spec = spec_for(&selected);
        let command = crate::analysis_preparation::build_ac_data_command(&spec).unwrap();
        if from_netlist {
            assert_eq!(command, ".ac DATA=points:1");
        }
        let run = crate::runner::pvt_point_evidence::run_declaration(
            &source,
            "AC table",
            QueuedAnalysis {
                spec,
                config: None,
                spec_options: Default::default(),
                analysis_line: command,
                numeric_override: None,
            },
            27.0,
            crate::execution::SavePolicy::RetainEngineProducedResults,
            &[],
        )
        .unwrap();
        assert_eq!(run.analyses.len(), 1);
        let analysis = &run.analyses[0];
        assert!(analysis.success, "{:?}", analysis.error_message);
        let output = analysis
            .waveforms
            .iter()
            .find(|waveform| waveform.name.eq_ignore_ascii_case("|V(out)|"))
            .unwrap();
        assert_eq!(
            output
                .x
                .read_whole()
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            [1000.0, 0.0, 1000.0]
        );
        for (actual, expected) in output
            .y
            .read_whole()
            .unwrap()
            .iter()
            .zip([0.5, 2.0 / 3.0, 0.2])
        {
            assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
        }
    }

    // Direct worker requests carry complete columns even without generated cards.
    let AnalysisSpec::AcData {
        table_name,
        frequencies,
        table_options,
    } = authored
    else {
        unreachable!()
    };
    let bare = "AC direct\n.param load=900\nV1 in 0 AC 1\nR1 in out 900\nR2 out 0 {load}\n.end\n";
    let bridge = crate::engine_bridge::EngineBridge::new();
    let run = |source: &str, frequencies: Vec<f64>, options: &AcDataTableOptions| {
        bridge.run_ac_data_with_source_path(
            source,
            None,
            &table_name,
            frequencies,
            options,
            None,
            &rspice_core::NoAbort,
        )
    };
    let SimulationResult::Ac {
        waveforms,
        frequencies: actual_axis,
        ..
    } = run(bare, frequencies.clone(), &table_options).unwrap()
    else {
        panic!("AC result")
    };
    assert_eq!(actual_axis, frequencies);
    for (actual, expected) in waveforms["V(OUT)"]
        .y_values
        .read_whole()
        .unwrap()
        .iter()
        .zip([0.5, 2.0 / 3.0, 0.2])
    {
        assert!((actual - expected).abs() < 1e-10);
    }
    let mut mismatch = table_options.clone();
    mismatch.parameter_columns[0].values[0] = 2000.0;
    assert!(
        run(&source, frequencies.clone(), &mismatch)
            .unwrap_err()
            .to_string()
            .contains("configured parameter values")
    );
    let reference = AcDataTableOptions {
        from_netlist: true,
        ..Default::default()
    };
    assert!(
        run(bare, Vec::new(), &reference)
            .unwrap_err()
            .to_string()
            .contains("unknown .DATA table")
    );
    for (name, values) in [
        ("HERTZ", "1 2 3"),
        ("LOAD", "1 2 3"),
        ("bad name", "1 2 3"),
        ("extra", "1 2"),
    ] {
        let mut invalid = draft.clone();
        invalid.parameter_columns.push(Default::default());
        let column = invalid.parameter_columns.last_mut().unwrap();
        column.name = name.into();
        column.values = values.into();
        assert!(invalid.to_config().is_err(), "{name}: {values}");
    }
}

#[test]
fn transient_noise_seed_inheritance_and_zero_scale_reach_the_solver() {
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    use rspice_simulation_contract::drafts::{TranNoise, TranSetup};
    use rspice_simulation_contract::worker_spec::WorkerAnalysisSpec;

    let draft = |seed: &str, scale: &str| TranSetup {
        stop: "64n".into(),
        step: "1n".into(),
        start: "0".into(),
        max_step: "1n".into(),
        uic: false,
        checkpoint: None,
        noise: TranNoise {
            enabled: true,
            fmax: "1G".into(),
            fmin: "1M".into(),
            seed: seed.into(),
            scale: scale.into(),
        },
        accuracy: None,
        ..Default::default()
    };
    let run = |seed: &str, scale: &str| {
        let json = serde_json::to_value(draft(seed, scale)).unwrap();
        let restored: TranSetup = serde_json::from_value(json.clone()).unwrap();
        let mut restored = AnalysisDraft::Transient(restored);
        restored.prepare_after_restore();
        assert!(restored.manifest_configuration_error().is_none());
        let AnalysisDraft::Transient(transient) = &restored else {
            unreachable!()
        };
        let settings = &transient.noise;
        assert_eq!(serde_json::to_value(transient).unwrap(), json);
        let spec = spec_for_draft(&restored).unwrap();
        spec.validate().unwrap();
        let wire = WorkerAnalysisSpec::from(&spec);
        let wire: WorkerAnalysisSpec =
            serde_json::from_value(serde_json::to_value(wire).unwrap()).unwrap();
        let restored = AnalysisSpec::from(wire);
        assert_eq!(spec, restored);
        let card = crate::analysis_preparation::build_transient_noise_command(&restored).unwrap();
        assert_eq!(card.contains("NOISESEED="), !seed.trim().is_empty());
        let source = format!(
            "transient noise controls\n.options seed=0\nV1 in 0 1\nR1 in out 10k\nR2 out 0 10k\n{card}\n.end\n"
        );
        let parsed = rspice_core::Netlist::parse(&source).unwrap();
        let noise = parsed.options.transient_noise.unwrap();
        assert_eq!(noise.seed, settings.parsed_seed().unwrap());
        assert_eq!(noise.scale, scale.parse::<f64>().unwrap());
        let result = crate::runner::pvt_point_evidence::run_declaration(
            &source,
            "Transient noise",
            QueuedAnalysis {
                spec: restored,
                config: None,
                spec_options: Default::default(),
                analysis_line: card,
                numeric_override: None,
            },
            27.0,
            crate::execution::SavePolicy::RetainEngineProducedResults,
            &[],
        )
        .unwrap();
        assert_eq!(result.analyses.len(), 1);
        let analysis = &result.analyses[0];
        assert!(analysis.success, "{:?}", analysis.error_message);
        assert_eq!(analysis.analysis_type, AnalysisType::TransientNoise);
        let output = analysis
            .waveforms
            .iter()
            .find(|waveform| {
                waveform.name.eq_ignore_ascii_case("out")
                    || waveform.name.eq_ignore_ascii_case("V(out)")
            })
            .unwrap();
        let time = output
            .x
            .read_whole()
            .unwrap()
            .iter()
            .copied()
            .collect::<Vec<_>>();
        let values = output
            .y
            .read_whole()
            .unwrap()
            .iter()
            .copied()
            .collect::<Vec<_>>();
        assert!(!time.is_empty());
        assert_eq!(time.len(), values.len());
        assert!(values.iter().all(|value| value.is_finite()));
        (time, values)
    };

    let inherited = run("", "1");
    let explicit_zero = run("0", "1");
    let another_seed = run("1", "1");
    let deterministic = run("0", "0");
    let doubled = run("0", "2");
    assert_eq!(
        inherited, explicit_zero,
        "blank seed inherits .OPTIONS SEED=0"
    );
    assert_ne!(
        explicit_zero.1, another_seed.1,
        "zero is a real random seed"
    );
    assert_eq!(explicit_zero.0, doubled.0);
    assert_eq!(explicit_zero.0, deterministic.0);
    assert!(
        explicit_zero
            .1
            .iter()
            .any(|value| (value - 0.5).abs() > 1e-8)
    );
    for ((single, double), silent) in explicit_zero.1.iter().zip(&doubled.1).zip(&deterministic.1) {
        assert!(
            (silent - 0.5).abs() < 1e-10,
            "zero scale preserves the DC divider solution"
        );
        assert!(((double - silent) - 2.0 * (single - silent)).abs() < 1e-10);
    }

    for seed in ["", "0", "18446744073709551615"] {
        assert!(spec_for_draft(&AnalysisDraft::Transient(draft(seed, "0"))).is_ok());
    }
    for seed in ["-1", "1.5", "18446744073709551616", "unfinished"] {
        assert!(
            spec_for_draft(&AnalysisDraft::Transient(draft(seed, "1"))).is_err(),
            "{seed}"
        );
    }
    for scale in ["-1", "NaN", "inf"] {
        assert!(
            spec_for_draft(&AnalysisDraft::Transient(draft("0", scale))).is_err(),
            "{scale}"
        );
    }
}

/// The report names each device as the engine does, so a device selected on
/// the drawing is requested under the name the engine knows it by: a resistor
/// drawn `C4` is `RC4`, an unnamed resistor is `R<id>`, a VCVS with an output
/// limit is the behavioural source `B1`, and a memristor is filed under its
/// keyword. Selected on the sheet of `/amp`, each is scoped by the instance
/// the deck writes, `xamp`.
#[test]
fn op_selected_devices_are_requested_by_their_engine_names() {
    use rspice_design::occurrence::DocumentOccurrence;
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::document::SchematicDocument;
    use rspice_design_model::Point;
    use rspice_design_model::cell_view::CellViewRef;

    let mut limited =
        Component::new(2, ComponentType::Vcvs, Point::new(200, 0)).with_name_value("E1", "2");
    limited.params = "vmax=1".to_owned();
    let schematic = SchematicDocument {
        components: vec![
            Component::new(1, ComponentType::Resistor, Point::new(0, 0))
                .with_name_value("C4", "1k"),
            limited,
            Component::new(3, ComponentType::Resistor, Point::new(400, 0)),
            Component::new(4, ComponentType::Memristor, Point::new(600, 0))
                .with_name_value("MR1", ""),
        ],
        ..SchematicDocument::default()
    };
    let selected = std::collections::HashSet::from([1, 2, 3, 4]);
    let mut amp = DocumentOccurrence::rooted(CellViewRef::new("work", "top", "schematic"));
    amp.descend(
        "amp".to_owned(),
        CellViewRef::new("work", "amp", "schematic"),
    );
    let requested = |selection_occurrence: Option<&DocumentOccurrence>| {
        let inputs: AnalysisInputs<'_, SimulationRun, AnalysisResult> = AnalysisInputs {
            sim_setup: &Default::default(),
            schematic: &schematic,
            testbench: &schematic,
            selected_components: &selected,
            selection_occurrence,
            runs: &[],
            active_run: None,
            project_revision: rspice_vocabulary::product::ObjectRevision::INITIAL,
            plan_payloads: &[],
        };
        let spec = crate::analysis_preparation::build_op_spec(&inputs, &Default::default())
            .expect("selected devices name canonical netlist elements");
        let AnalysisSpec::DcOp {
            selected_devices, ..
        } = spec
        else {
            panic!("an OP draft builds an OP spec: {spec:?}");
        };
        selected_devices
    };

    assert_eq!(requested(None), ["B1", "R3", "RC4", "YMEMRISTOR!MR1"]);
    assert_eq!(
        requested(Some(&amp)),
        ["xamp.b1", "xamp.r3", "xamp.rc4", "xamp.ymemristor!mr1"]
    );
}
