//! An imported LTspice drawing lands as project content a run reads: its
//! cells, its analyses in a plan, its parameters as design variables, its
//! model text and included files as model libraries, and what has no place
//! as text on its sheet.

use rspice_design::foreign_schematic::{ForeignCard, ForeignCardRole, ForeignTool};
use rspice_design_model::Point;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::config::NoiseSweepType;
use rspice_simulation_contract::options::IntegrationMethod;
use rspice_ui_kit::raster::HeadlessContext as _;

use super::plan::{ForeignPlan, plan_from_cards};
use super::*;
use rspice_simulation_contract::run_set::RunSetDimensionKind;

/// The answer of a reader who has an imported drawing run as its file says.
fn as_the_file_says(_: &ImportQuestion) -> ImportAnswer {
    ImportAnswer::Schematic
}

fn card(role: ForeignCardRole, text: &str) -> ForeignCard {
    ForeignCard {
        position: Point::new(10, 20),
        role,
        text: text.to_owned(),
        tokens: rspice_design::netlist_document::card_tokens(text),
    }
}

#[test]
fn analysis_cards_become_the_drafts_of_their_analyses() {
    use ForeignCardRole::Analysis;
    let plan = plan_cards(vec![
        card(Analysis, ".tran 0 10m 1m 1u uic startup"),
        card(Analysis, ".ac oct 20 10 1meg"),
        card(Analysis, ".dc V1 0 5 0.1 V2 0 1 0.5"),
        card(Analysis, ".noise V(out) V1 dec 10 1 100k"),
        card(Analysis, ".tf V(out) Vin"),
        card(Analysis, ".op"),
        card(Analysis, ".ac list 1 10 100"),
    ]);
    let drafts = plan
        .analyses
        .iter()
        .map(|(_, draft)| draft)
        .collect::<Vec<_>>();
    let AnalysisDraft::Transient(tran) = drafts[0] else {
        panic!("a transient draft, not {:?}", drafts[0]);
    };
    // A zero print step is the source program's "choose one": a grid fine
    // enough to keep the peaks of the steps it would have kept.
    assert_eq!(
        (
            tran.stop.as_str(),
            tran.step.as_str(),
            tran.start.as_str(),
            tran.max_step.as_str(),
            tran.uic
        ),
        ("10m", "100n", "1m", "1u", true)
    );
    let AnalysisDraft::Ac(ac) = drafts[1] else {
        panic!("an AC draft");
    };
    assert_eq!(
        (
            ac.sweep,
            ac.points.as_str(),
            ac.fstart.as_str(),
            ac.fstop.as_str()
        ),
        (1, "20", "10", "1meg")
    );
    let AnalysisDraft::DcSweep(dc) = drafts[2] else {
        panic!("a DC draft");
    };
    assert_eq!(
        (
            dc.source.as_str(),
            dc.stop.as_str(),
            dc.step.as_str(),
            dc.nested
        ),
        ("V1", "5", "0.1", true)
    );
    assert_eq!((dc.source2.as_str(), dc.step2.as_str()), ("V2", "0.5"));
    let AnalysisDraft::Noise(noise) = drafts[3] else {
        panic!("a noise draft");
    };
    assert_eq!(
        (noise.output.as_str(), noise.input.as_str(), noise.sweep),
        ("V(out)", "V1", NoiseSweepType::Decade)
    );
    let AnalysisDraft::TransferFunction(xf) = drafts[4] else {
        panic!("a transfer-function draft");
    };
    assert_eq!(
        (xf.output_expression.as_str(), xf.input_source.as_str()),
        ("V(out)", "Vin")
    );
    assert!(matches!(drafts[5], AnalysisDraft::OperatingPoint(_)));
    assert_eq!(drafts.len(), 6);
    assert_eq!(plan.kept.len(), 1, "the list sweep stays on the sheet");
    assert!(plan.dropped[0].contains("`startup`"), "{:?}", plan.dropped);

    let setup = crate::workbench::app_state::AppState::default()
        .model
        .sim_setup
        .clone();
    for draft in drafts {
        assert_eq!(
            setup.analysis_draft_validation_error(draft),
            None,
            "{draft:?}"
        );
    }
}

/// LTspice's stop at steady state comes across as the transient's own
/// fields: `steady` without `nodiscard` drops the start-up, as its author
/// meant, `nodiscard` keeps it, and the `.options` settings and `.wave` files
/// that tune and record the run are the transient's settings and WAV rows. A
/// file the engine will not write stays on the sheet with its reason.
#[test]
fn an_imported_steady_state_stop_keeps_its_settings_and_its_wav_files() {
    use ForeignCardRole::{Analysis, Options, Other};
    let plan = plan_cards(vec![
        card(Analysis, ".tran 0 5m steady"),
        card(
            Options,
            ".options sstol=2m ststclocks=4 ststnode=sw reltol=1m",
        ),
        card(Other, ".wave out.wav 24 48k V(out) {V(out)/2}"),
        card(Other, r".wave C:\out.wav 16 44.1k V(out)"),
    ]);
    let [(_, AnalysisDraft::Transient(tran))] = plan.analyses.as_slice() else {
        panic!("one transient draft, not {:?}", plan.analyses);
    };
    assert!(tran.steady.enabled, "{tran:?}");
    assert!(
        !tran.steady.keep_startup,
        "steady without nodiscard drops the start-up"
    );
    assert_eq!(
        (
            tran.steady.tolerance.as_str(),
            tran.steady.delay.as_str(),
            tran.steady.cycles.as_str(),
            tran.steady.node.as_str()
        ),
        ("2m", "", "4", "sw")
    );
    assert_eq!(plan.options.reltol, 1e-3);
    let [file] = tran.wave_files.as_slice() else {
        panic!("one WAV file, not {:?}", tran.wave_files);
    };
    assert_eq!(
        (
            file.file.as_str(),
            file.bits.as_str(),
            file.signals.as_slice()
        ),
        (
            "out.wav",
            "24",
            ["V(out)".to_owned(), "V(out)/2".to_owned()].as_slice()
        )
    );
    assert_eq!(
        rspice_simulation_contract::spice_value::parse_spice_value_checked(&file.rate),
        Ok(48e3)
    );
    assert_eq!(
        plan.kept
            .iter()
            .map(|(_, reason)| reason.as_str())
            .collect::<Vec<_>>(),
        [
            ".WAVE cannot write C:\\out.wav, because it is an absolute path, and a deck writes \
             only inside its own folder."
        ]
    );
    assert!(plan.notices.is_empty(), "{:?}", plan.notices);

    let plan = plan_cards(vec![card(Analysis, ".tran 0 5m steady nodiscard")]);
    let [(_, AnalysisDraft::Transient(tran))] = plan.analyses.as_slice() else {
        panic!("one transient draft");
    };
    assert!(tran.steady.enabled && tran.steady.keep_startup, "{tran:?}");

    // With no transient to hold them they pass through to the deck.
    let plan = plan_cards(vec![
        card(Analysis, ".op"),
        card(Options, ".options sstol=2m"),
        card(Other, ".wave out.wav 16 44.1k V(out)"),
    ]);
    assert_eq!(
        plan.directive_cards
            .iter()
            .map(|card| card.text.as_str())
            .collect::<Vec<_>>(),
        [".options sstol=2m", ".wave out.wav 16 44.1k V(out)"]
    );
}

/// LTspice 26.1.1 and QSPICE, batch, with `.tran 1m` against `.tran 1u 1m`,
/// `.tran 100n 1m` and `.tran 10n 1m`: the same accepted steps, the same
/// stored points, and a largest step of 976.6 ns every time.
#[test]
fn a_stated_print_step_moves_neither_the_stored_points_nor_the_solver_limit() {
    let transient = |tool, text: &str| {
        let plan = plan_from_cards(
            vec![card(ForeignCardRole::Analysis, text)],
            tool,
            &SchematicDocument::default(),
            |_| None,
        );
        let [(_, AnalysisDraft::Transient(tran))] = plan.analyses.as_slice() else {
            panic!("one transient analysis from `{text}`");
        };
        (tran.stop.clone(), tran.step.clone(), tran.max_step.clone())
    };
    for tool in [ForeignTool::Ltspice, ForeignTool::Qspice] {
        let unstated = transient(tool, ".tran 1m");
        assert_eq!(
            unstated,
            ("1m".to_owned(), "10n".to_owned(), "976.5625n".to_owned())
        );
        for text in [
            ".tran 0 1m",
            ".tran 1u 1m",
            ".tran 100u 1m",
            ".tran 10n 1m",
            ".tran 1f 1m",
        ] {
            assert_eq!(transient(tool, text), unstated, "{text}");
        }
    }
}

/// A stated maximum replaces LTspice's ceiling; QSPICE keeps the lower of the
/// two (`.tran 0 1m 0 10u` runs at 10 us in LTspice and 976.6 ns in QSPICE).
#[test]
fn a_stated_maximum_step_is_the_limit_the_source_program_applies() {
    let maximum = |tool, text: &str| {
        let plan = plan_from_cards(
            vec![card(ForeignCardRole::Analysis, text)],
            tool,
            &SchematicDocument::default(),
            |_| None,
        );
        let [(_, AnalysisDraft::Transient(tran))] = plan.analyses.as_slice() else {
            panic!("one transient analysis from `{text}`");
        };
        tran.max_step.clone()
    };
    let coarse = ".tran 0 1m 0 10u";
    let fine = ".tran 0 1m 0 100n";
    assert_eq!(maximum(ForeignTool::Ltspice, coarse), "10u");
    assert_eq!(maximum(ForeignTool::Qspice, coarse), "976.5625n");
    assert_eq!(maximum(ForeignTool::Ltspice, fine), "100n");
    assert_eq!(maximum(ForeignTool::Qspice, fine), "100n");
}

#[test]
fn parameters_options_and_temperature_find_their_plan_places() {
    let plan = plan_cards(vec![
        card(ForeignCardRole::Analysis, ".tran 1m"),
        card(ForeignCardRole::Parameter, ".param R=1k Gain={R/100}"),
        // LTspice also reads spaced and bare assignments.
        card(
            ForeignCardRole::Parameter,
            ".param Vdd = 15 sel 3 RG = {RF / 2} ; the supply",
        ),
        card(
            ForeignCardRole::Options,
            ".options reltol=1e-4 method=gear plotwinsize=0 cshunt=1p",
        ),
        card(ForeignCardRole::Temperature, ".temp 50"),
        card(ForeignCardRole::Temperature, ".temp 0 25 50"),
        card(ForeignCardRole::ModelText, ".model D1N D(Is=1n)"),
        card(ForeignCardRole::Step, ".step param R 1k 2k 1k"),
        card(ForeignCardRole::SourceOnly, ".backanno"),
        card(ForeignCardRole::Other, "K1 L1 L2 1"),
        card(ForeignCardRole::Other, ".nodeset V(out)=0"),
        card(ForeignCardRole::Other, ".four 1k V(out)"),
        card(ForeignCardRole::Other, ".plot tran V(out)"),
    ]);
    let [(_, AnalysisDraft::Transient(tran))] = plan.analyses.as_slice() else {
        panic!("one transient analysis");
    };
    // No times but the stop: the grid is fine and the solver limit is the
    // source program's.
    assert_eq!(
        (tran.step.as_str(), tran.max_step.as_str()),
        ("10n", "976.5625n")
    );
    let variables = plan
        .variables
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(variables, [("R", "1k"), ("Vdd", "15"), ("sel", "3")]);
    assert_eq!(plan.options.reltol, 1e-4);
    assert_eq!(plan.options.method, IntegrationMethod::Gear2);
    assert_eq!(plan.temperature, Some(50.0));
    let kept = plan
        .kept
        .iter()
        .map(|(card, _)| card.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        kept,
        [".options cshunt=1p", ".four 1k V(out)", ".plot tran V(out)"]
    );
    // A card the netlist can carry and the plan has no field for, the
    // drawing's own models and expressions among them, goes onto its block's
    // SPICE directive note; an analysis there would be refused, so it stays.
    let carried = plan
        .directive_cards
        .iter()
        .map(|card| card.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        carried,
        [
            ".param Gain={R/100}",
            ".param RG={RF / 2}",
            ".model D1N D(Is=1n)",
            "K1 L1 L2 1",
            ".nodeset V(out)=0"
        ]
    );
    assert!(plan.notices[0].contains("plotwinsize=0"));
    // A temperature list and a stepped parameter are axes of the run set.
    assert_eq!(
        axes(&plan),
        [
            (RunSetDimensionKind::Temperature, vec![0.0, 25.0, 50.0]),
            (RunSetDimensionKind::Parameter, vec![1e3, 2e3]),
        ]
    );
}

/// Every assignment of a parameter block reaches the plan: an expression
/// spaced around its operators, and several assignments on a card, as
/// QSPICE and LTspice read them (a = 3, c = 4, b = 5, d = 6, g = 4, f = 3
/// in batch runs of these cards on both, LTspice 26.1.1).
#[test]
fn a_parameter_card_reads_spaced_expressions_and_every_assignment() {
    let plan = plan_cards(vec![
        card(
            ForeignCardRole::Parameter,
            ".param a = 1 + 2 c = 4 b 5 d = a *\n+ 2",
        ),
        card(ForeignCardRole::Parameter, ".param g = 2*(1 + 1) f=3"),
    ]);
    assert_eq!(
        plan.variables,
        [
            ("c".to_owned(), "4".to_owned()),
            ("b".to_owned(), "5".to_owned()),
            ("f".to_owned(), "3".to_owned()),
        ]
    );
    let on_sheet = plan
        .directive_cards
        .iter()
        .map(|card| card.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(on_sheet, [".param a=1 + 2 d=a * 2", ".param g=2*(1 + 1)"]);
    assert!(plan.kept.is_empty(), "{:?}", plan.kept);
}

/// A repeated assignment is one design variable; two that differ both stay,
/// in source order.
#[test]
fn a_parameter_written_twice_is_one_variable_and_two_values_stay_in_order() {
    let plan = plan_cards(vec![
        card(ForeignCardRole::Parameter, ".param a=1"),
        card(ForeignCardRole::Parameter, ".param A=1"),
        card(ForeignCardRole::Parameter, ".param b=1"),
        card(ForeignCardRole::Parameter, ".param b=2"),
    ]);
    assert_eq!(
        plan.variables,
        [
            ("a".to_owned(), "1".to_owned()),
            ("b".to_owned(), "1".to_owned()),
            ("b".to_owned(), "2".to_owned()),
        ]
    );
}

/// A drawing's `1m` is a millihertz, and its sweep starts there with nothing
/// to put right.
#[test]
fn a_sweep_that_starts_below_a_hertz_is_imported_at_that_frequency() {
    use rspice_simulation_contract::spice_value::parse_spice_value_checked;
    let plan = plan_cards(vec![
        card(ForeignCardRole::Analysis, ".ac dec 10 1m 100"),
        card(
            ForeignCardRole::Analysis,
            ".noise V(out) V1 dec 10 2.5m 500M",
        ),
        card(ForeignCardRole::Analysis, ".tf V(out) dec 10 10m 1k"),
    ]);
    let test = RSpiceApp::test_instance().state.model.sim_setup;
    let mut sweeps = Vec::new();
    for (card, draft) in &plan.analyses {
        let refused = test.analysis_draft_refusals(draft);
        assert!(refused.is_empty(), "{}: {refused:?}", card.text);
        let (start, stop) = match draft {
            AnalysisDraft::Ac(ac) => (&ac.fstart, &ac.fstop),
            AnalysisDraft::Noise(noise) => (&noise.fstart, &noise.fstop),
            AnalysisDraft::TransferFunction(xf) => (&xf.band.fstart, &xf.band.fstop),
            other => panic!("{}: {other:?}", card.text),
        };
        sweeps.push([start, stop].map(|text| parse_spice_value_checked(text)));
    }
    assert_eq!(
        sweeps,
        [
            [Ok(1e-3), Ok(100.0)],
            [Ok(2.5e-3), Ok(0.5)],
            [Ok(1e-2), Ok(1e3)]
        ]
    );
}

/// LTspice, QSPICE and ngspice were run with these spellings: each reads
/// `10MHz` as 0.01 Hz in either case, `10x` as 10 Hz and `10MegHz` as 10 MHz.
#[test]
fn an_imported_card_keeps_the_frequency_its_own_program_reads() {
    use rspice_simulation_contract::spice_value::parse_spice_value_checked;
    for (written, hertz) in [
        ("10MHz", 0.01),
        ("10mHz", 0.01),
        ("10x", 10.0),
        ("10MegHz", 1e7),
        ("10kHz", 1e4),
        ("1e3Hz", 1e3),
        ("10", 10.0),
    ] {
        let plan = plan_cards(vec![card(
            ForeignCardRole::Analysis,
            &format!(".ac dec 10 {written} 1g"),
        )]);
        let Some((_, AnalysisDraft::Ac(ac))) = plan.analyses.first() else {
            panic!("{written}: {:?}", plan.kept);
        };
        assert_eq!(
            parse_spice_value_checked(&ac.fstart),
            Ok(hertz),
            "{written}"
        );
    }
}

/// A step that only cycles Monte Carlo runs keeps its whole sweep in the
/// plan: the first value states the variable once, and every value is an
/// axis point.
#[test]
fn a_monte_carlo_step_keeps_every_point_of_its_sweep() {
    let plan = plan_cards(vec![
        card(ForeignCardRole::Analysis, ".ac oct 100 300K 10Meg"),
        card(
            ForeignCardRole::Step,
            ".step param X 0 20 1 ; cycles the draws",
        ),
    ]);
    let axes = axes(&plan);
    assert_eq!(axes.len(), 1);
    assert_eq!(axes[0].0, RunSetDimensionKind::Parameter);
    assert_eq!(axes[0].1, (0..=20).map(f64::from).collect::<Vec<_>>());
    assert_eq!(plan.variables, [("X".to_owned(), "0".to_owned())]);
    assert!(plan.kept.is_empty(), "{:?}", plan.kept);
}

fn plan_cards(cards: Vec<ForeignCard>) -> ForeignPlan {
    plan_from_cards(
        cards,
        ForeignTool::Ltspice,
        &SchematicDocument::default(),
        |_| None,
    )
}

fn axes(plan: &ForeignPlan) -> Vec<(RunSetDimensionKind, Vec<f64>)> {
    plan.sweeps
        .iter()
        .map(|(_, dimension)| (dimension.kind(), dimension.canonical_values()))
        .collect()
}

#[test]
fn stepped_runs_are_run_set_axes_and_measurements_are_plan_measurements() {
    use ForeignCardRole::{Analysis, Measurement, Step};
    let mut document = SchematicDocument::default();
    document.components.push(
        rspice_design::schematic::component::Component::new(
            1,
            rspice_design::schematic::component_type::ComponentType::VoltageSource,
            Point::new(0, 0),
        )
        .with_name_value("V1".to_owned(), "DC 5".to_owned()),
    );
    let plan = plan_from_cards(
        vec![
            card(Measurement, ".meas peak MAX V(out) ; the highest output"),
            card(Analysis, ".tran 0 1m"),
            card(Step, ".step dec param C 1n 100n 1"),
            card(Step, ".step param X .1 .3 .1"),
            card(Step, ".step V1 list 1 2"),
            card(Step, ".step NPN 2N2222(Vaf) 50 100 25"),
            card(Step, ".step param C list 1 2"),
            card(Step, ".step V9 1 2 1"),
            card(Measurement, ".meas AC gain FIND V(out) AT 1k"),
            card(
                Measurement,
                ".measure tran fall FIND time WHEN V(out)=0.5 FALL=1",
            ),
            card(Measurement, ".meas TRAN late FIND V(out) AT fall"),
        ],
        ForeignTool::Ltspice,
        &document,
        |_| None,
    );
    assert_eq!(
        axes(&plan),
        [
            (RunSetDimensionKind::Parameter, vec![1e-9, 1e-8, 1e-7]),
            (RunSetDimensionKind::Parameter, vec![0.1, 0.2, 0.3]),
            (RunSetDimensionKind::Source, vec![1.0, 2.0]),
        ]
    );
    let (_, stepped) = &plan.sweeps[1];
    assert_eq!(
        stepped
            .values()
            .iter()
            .map(|value| value.lexical.as_str())
            .collect::<Vec<_>>(),
        ["100m", "200m", "300m"],
        "a sum's binary residue is not a value of its own"
    );
    assert_eq!(plan.sweeps[2].1.target.source(), Some("V1"));
    // A parameter the drawing only steps is a design variable at its first
    // value, so the reference point runs too.
    assert!(
        plan.variables
            .iter()
            .any(|(name, value)| name == "C" && value == "1n"),
        "{:?}",
        plan.variables
    );
    let statements = plan
        .measurements
        .iter()
        .map(|(_, definition)| {
            assert!(definition.define_measurement);
            definition.expression.as_str()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        statements,
        [
            ".MEAS TRAN peak MAX V(out)",
            ".MEAS TRAN fall FIND time WHEN V(out)=0.5 FALL=1",
            ".MEAS TRAN late FIND V(out) AT fall"
        ]
    );
    let kept = plan
        .kept
        .iter()
        .map(|(card, reason)| {
            (
                card.text.split_whitespace().nth(1).unwrap_or_default(),
                reason.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(kept.len(), 4, "{kept:?}");
    assert!(kept[0].1.contains("model parameter"), "{kept:?}");
    assert!(kept[1].1.contains("already steps"), "{kept:?}");
    assert!(kept[2].1.contains("\u{201c}V9\u{201d}"), "{kept:?}");
    assert!(kept[3].1.contains("no AC analysis"), "{kept:?}");
}

#[test]
fn sweeps_and_measurements_without_an_analysis_stay_on_the_sheet() {
    let plan = plan_cards(vec![
        card(ForeignCardRole::Step, ".step param R list 1 2"),
        card(ForeignCardRole::Measurement, ".meas TRAN peak MAX V(out)"),
    ]);
    assert!(plan.sweeps.is_empty() && plan.measurements.is_empty());
    assert_eq!(plan.kept.len(), 2);
}

#[test]
fn an_analysis_the_plan_refuses_stays_on_the_sheet() {
    let plan = plan_from_cards(
        vec![card(ForeignCardRole::Analysis, ".tran 1m")],
        ForeignTool::Ltspice,
        &SchematicDocument::default(),
        |_| Some("refused".to_owned()),
    );
    assert!(plan.analyses.is_empty());
    assert_eq!(plan.kept[0].1, "refused");
}

/// A drawing folder with an LTspice schematic, a symbol RSpice has no part
/// for beside it, and a model file it includes.
fn drawing_folder() -> PathBuf {
    // The clock ticks in microseconds on macOS, so two tests starting
    // together would share one folder and one's cleanup would take the
    // other's drawings: each folder is numbered as well.
    static FOLDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let folder = std::env::temp_dir().join(format!(
        "rspice-ltspice-import-{}-{}-{}",
        std::process::id(),
        FOLDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&folder).expect("drawing folder");
    std::fs::write(
        folder.join("buffer.asy"),
        "Version 4\nSymbolType CELL\nRECTANGLE Normal -32 -32 32 32\nSYMATTR Prefix X\n\
         SYMATTR Value BUF1\nPIN -32 0 NONE 0\nPINATTR PinName IN\nPINATTR SpiceOrder 1\n\
         PIN 32 0 NONE 0\nPINATTR PinName OUT\nPINATTR SpiceOrder 2\n",
    )
    .expect("symbol");
    std::fs::write(
        folder.join("buffers.lib"),
        ".subckt BUF1 in out\nE1 out 0 in 0 1\n.ends BUF1\n",
    )
    .expect("model file");
    std::fs::write(
        folder.join("filter.asc"),
        "Version 4\nSHEET 1 880 680\n\
         WIRE 96 96 32 96\nWIRE 208 96 176 96\nWIRE 288 96 208 96\nWIRE 320 96 288 96\n\
         FLAG 32 176 0\nFLAG 208 160 0\nFLAG 288 96 out\nFLAG 384 96 buffered\n\
         SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value PULSE(0 1 0 1n 1n 5m 10m)\n\
         SYMBOL res 192 80 R90\nSYMATTR InstName R1\nSYMATTR Value {R}\n\
         SYMBOL cap 192 96 R0\nSYMATTR InstName C1\nSYMATTR Value 1u\n\
         SYMBOL buffer 352 96 R0\nSYMATTR InstName U1\n\
         TEXT 32 240 Left 2 !.tran 0 20m 0 10u\\n.param R=1k\\n.include buffers.lib\n\
         TEXT 32 270 Left 2 !.step param R list 1k 2k\\n.meas TRAN vmax MAX V(out)\n\
         TEXT 32 300 Left 2 !.model D1N D(Is=1n)\\n.nodeset V(out)=0\n",
    )
    .expect("schematic");
    folder
}

#[test]
fn an_imported_schematic_is_project_content_a_run_reads() {
    let folder = drawing_folder();
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let library = app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();

    let summary = import_foreign_schematic_file(
        &mut app,
        &folder.join("filter.asc"),
        ForeignTool::Ltspice,
        &mut as_the_file_says,
    )
    .expect("the schematic imports");
    assert!(summary.contains("LTspice"), "{summary}");

    let model = &app.state.model;
    let log = model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    let cells = model
        .library_manager
        .get_library(&library)
        .expect("the active library")
        .cells
        .values()
        .map(|cell| cell.name.clone())
        .collect::<Vec<_>>();
    assert!(cells.iter().any(|cell| cell == "filter"), "{cells:?}");
    assert!(cells.iter().any(|cell| cell == "buffer"), "{cells:?}");
    // An empty project simulates what it imported.
    assert_eq!(model.workspace.content.project.top_cell, "filter");
    assert_eq!(model.workspace.content.active_view.cell, "filter");

    assert_eq!(
        model.sim_setup.active_plan_name().as_str(),
        "filter",
        "{log:#?}"
    );
    let plan = model
        .sim_setup
        .stable_analysis_plan()
        .expect("the imported plan");
    let [instance] = plan.instances() else {
        panic!("one analysis, not {}", plan.instances().len());
    };
    let AnalysisDraft::Transient(tran) = instance.draft() else {
        panic!("a transient analysis");
    };
    assert_eq!((tran.stop.as_str(), tran.max_step.as_str()), ("20m", "10u"));
    // The deck's own `.save` cards are not carried over, so the run keeps
    // every waveform, as the import notice says.
    assert_eq!(
        model.sim_setup.save_policy.output_selection_mode,
        rspice_app_state::state::OutputSelectionMode::SaveAll
    );
    let variables = &model
        .workspace
        .content
        .plan_data(plan.id())
        .expect("the imported plan's payload")
        .design_variables;
    assert_eq!(
        variables
            .iter()
            .map(|variable| (variable.name.as_str(), variable.expression.as_str()))
            .collect::<Vec<_>>(),
        [("R", "1k")]
    );

    let libraries = model
        .model_library_manager
        .libraries_sorted()
        .into_iter()
        .map(|library| library.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(libraries, ["buffers"]);

    // The cards the plan and the model files took leave the sheet; the
    // drawing's own model and the start-up guess, which no plan field holds,
    // are a SPICE directive note where the block stood, and run from there.
    let document = model.schematic.document();
    let notes = document
        .design_notes
        .iter()
        .map(|note| (note.kind, note.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [(
            rspice_app_state::state::DesignNoteKind::SpiceDirective,
            ".model D1N D(Is=1n)\n.nodeset V(out)=0"
        )]
    );
    assert!(
        log.iter()
            .any(|line| line == "`.nodeset V(out)=0` runs from the SPICE directive on the sheet."),
        "{log:#?}"
    );

    // The stepped parameter is an axis of the plan's run set and the
    // measurement a plan measurement; both reach a prepared run as they are.
    let axes = model
        .sim_setup
        .run_set
        .enabled_dimensions()
        .map(|dimension| (dimension.target.names_text(), dimension.canonical_values()))
        .collect::<Vec<_>>();
    assert_eq!(axes, [("R".to_owned(), vec![1e3, 2e3])]);
    let measurements = model
        .workspace
        .content
        .plan_data(plan.id())
        .expect("the imported plan's payload")
        .specification_definitions
        .iter()
        .map(|definition| definition.expression.clone())
        .collect::<Vec<_>>();
    assert_eq!(measurements, [".MEAS TRAN vmax MAX V(out)"]);

    let checked = app
        .state
        .run_active_design_checks()
        .expect("the imported schematic is checked");
    assert!(!checked.has_errors(), "{checked:#?}");
    let prepared = rspice_app_runs::simulation::controller::SimulationController::new()
        .preflight_run_set(&app.state)
        .expect("the imported schematic prepares a run with no further step");
    assert_eq!((prepared.pvt_point_count, prepared.task_count), (2, 2));
    std::fs::remove_dir_all(&folder).ok();
}

/// A file the drawing includes that also holds a part's subcircuit is bound
/// once. Binding it again for the part changed nothing, and the import
/// listed "buffers.lib could not be added as a model file: The
/// model file is as it was, so nothing changed." among what did not
/// come across, though the library was bound and the part ran from it.
#[test]
fn a_model_file_a_part_reads_is_bound_once_and_nothing_is_said_against_it() {
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;

    let folder = drawing_folder();
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let summary = import_foreign_schematic_file(
        &mut app,
        &folder.join("filter.asc"),
        ForeignTool::Ltspice,
        &mut as_the_file_says,
    )
    .expect("the schematic imports");
    std::fs::remove_dir_all(&folder).ok();
    assert!(!summary.contains("did not come across"), "{summary}");
    let listed = listing(&app.state);
    let rows = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| row.message)
        .collect::<Vec<_>>();
    assert!(
        !rows.iter().any(|row| row.contains("buffers.lib")),
        "{rows:?}"
    );
    let bound = app
        .state
        .model
        .model_library_manager
        .libraries_sorted()
        .into_iter()
        .filter(|library| library.name == "buffers")
        .count();
    assert_eq!(bound, 1);
}

/// Run the active plan as the Run command does, through its checks, to the end.
fn run_the_active_plan(app: &mut RSpiceApp) {
    // The frame after an import, on which the controller lets go of the
    // design it replaced; a check started before it would be dropped with it.
    app.simulation_controller
        .update(&mut app.state, &*app.export_workflow_io);
    rspice_app_runs::workbench::preflight::start(
        &mut app.state,
        &mut app.simulation_controller,
        true,
    );
    app.settle_preflight();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        app.simulation_controller
            .update(&mut app.state, &*app.export_workflow_io);
        let execution = &app.state.model.simulation.execution;
        if !app.simulation_controller.is_running()
            && !execution.has_active_execution()
            && !execution.trigger_simulation
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the run did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The current the newest run drew through source `V1`, by its magnitude.
fn v1_current(app: &RSpiceApp) -> f64 {
    source_current(app, "v1")
}

/// The current the newest run drew through `source`, by its magnitude.
fn source_current(app: &RSpiceApp, source: &str) -> f64 {
    let run = app.state.model.simulation.active_run().expect("a run");
    assert!(run.success, "{:?}", run.analyses);
    let op = run
        .analyses
        .iter()
        .find_map(|analysis| analysis.dc_op.as_ref())
        .expect("the run retained its operating point");
    op.branch_currents
        .iter()
        .find(|value| value.name.to_ascii_lowercase().contains(source))
        .unwrap_or_else(|| panic!("no {source} current in {:?}", op.branch_currents))
        .value
        .abs()
}

/// Two drawings may each define one model or one parameter with their own
/// text. The lines stay on the sheet they came with, and a part whose model
/// the drawing takes from a file names that file, so a run of either drawing
/// reads its own, whichever was imported first.
#[test]
fn two_drawings_that_define_one_name_each_run_their_own() {
    let drawing = |cards: &str| {
        format!(
            "Version 4\nSHEET 1 880 680\nWIRE 96 96 32 96\nWIRE 192 96 96 96\n\
             FLAG 32 176 0\nFLAG 96 160 0\nFLAG 192 176 0\n\
             SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value 0.3\n\
             SYMBOL diode 80 96 R0\nSYMATTR InstName D1\nSYMATTR Value MYD\n\
             SYMBOL res 176 80 R0\nSYMATTR InstName R1\nSYMATTR Value {{Rf}}\n\
             TEXT 32 240 Left 2 !.op\\n.param R0=1k\nTEXT 32 270 Left 2 !{cards}\n"
        )
    };
    let diode = |saturation: f64| saturation * ((0.3_f64 / 0.025_864_9).exp() - 1.0);
    each_drawing_runs_as_it_says(
        &[
            (
                "one",
                drawing(".model MYD D(Is=1n)\\n.param Rf={3*R0}"),
                "",
                diode(1e-9) + 0.3 / 3e3,
            ),
            (
                "two",
                drawing(".model MYD D(Is=2n)\\n.param Rf={1*R0}"),
                "",
                diode(2e-9) + 0.3 / 1e3,
            ),
        ],
        &[],
    );
    // The same two diodes, each from a file beside its drawing. The two
    // files bear one name, so the project calls the later one otherwise.
    each_drawing_runs_as_it_says(
        &[
            (
                "one",
                drawing(".lib parts.lib\\n.param Rf=3k"),
                ".model MYD D(Is=1n)\n",
                diode(1e-9) + 0.3 / 3e3,
            ),
            (
                "two",
                drawing(".lib parts.lib\\n.param Rf=1k"),
                ".model MYD D(Is=2n)\n",
                diode(2e-9) + 0.3 / 1e3,
            ),
        ],
        &["parts", "parts_2"],
    );
}

/// Import two drawings, each a name, its text and the text of the `parts.lib`
/// beside it, into one project in either order, and run both: each draws its
/// own current from V1. `files` are the project's model files afterwards.
fn each_drawing_runs_as_it_says(drawings: &[(&str, String, &str, f64); 2], files: &[&str]) {
    for order in [[0, 1], [1, 0]] {
        let folder = drawing_folder();
        let mut app = RSpiceApp::test_instance();
        app.state.open_project_session();
        let mut plans = Vec::new();
        for (name, text, parts, _) in order.map(|index| &drawings[index]) {
            let beside = folder.join(name);
            std::fs::create_dir_all(&beside).expect("a folder of its own");
            std::fs::write(beside.join("parts.lib"), parts).expect("model file");
            let file = beside.join(format!("{name}.asc"));
            std::fs::write(&file, text).expect("schematic");
            import_foreign_schematic_file(
                &mut app,
                &file,
                ForeignTool::Ltspice,
                &mut as_the_file_says,
            )
            .expect("the schematic imports");
            plans.push(
                app.state
                    .model
                    .sim_setup
                    .stable_analysis_plan()
                    .expect("a plan")
                    .id(),
            );
        }
        assert_eq!(model_files(&app), files);
        for place in [1, 0] {
            let (name, _, _, expected) = &drawings[order[place]];
            // The first drawing's test runs it again without the project's
            // top cell being touched.
            app.state
                .model
                .sim_setup
                .activate_plan(plans[place])
                .expect("each drawing's plan is retained");
            run_the_active_plan(&mut app);
            let current = v1_current(&app);
            assert!(
                (current / expected - 1.0).abs() < 1e-3,
                "{name}, imported {order:?}: {current} against {expected}"
            );
        }
        std::fs::remove_dir_all(&folder).ok();
    }
}

/// A block's own `.param` and `.model` act inside the block alone, as
/// LTspice writes them inside its subcircuit: the top sheet keeps its own
/// value and model of the same names, and a placed copy that gives the
/// parameter a value runs with it. The block's analysis, which LTspice
/// ignores, stays on its sheet as text.
#[test]
fn a_blocks_own_parameters_and_models_act_inside_the_block() {
    let folder = drawing_folder();
    std::fs::write(
        folder.join("stage.asy"),
        "Version 4\nSymbolType BLOCK\nRECTANGLE Normal -32 -32 32 32\n\
         PIN -32 0 LEFT 8\nPINATTR PinName IN\nPINATTR SpiceOrder 1\n\
         PIN 32 0 RIGHT 8\nPINATTR PinName D\nPINATTR SpiceOrder 2\n",
    )
    .expect("symbol");
    std::fs::write(
        folder.join("stage.asc"),
        "Version 4\nSHEET 1 880 680\nWIRE 0 96 0 80\n\
         FLAG 0 80 IN\nIOPIN 0 80 In\nFLAG 160 96 D\nIOPIN 160 96 In\n\
         FLAG 0 176 0\nFLAG 160 160 0\n\
         SYMBOL res -16 80 R0\nSYMATTR InstName R1\nSYMATTR Value {Rf}\n\
         SYMBOL diode 144 96 R0\nSYMATTR InstName D1\nSYMATTR Value DX\n\
         TEXT 0 240 Left 2 !.param Rf=1k\\n.model DX D(Is=2n)\\n.tran 1m\n",
    )
    .expect("block");
    let file = folder.join("top.asc");
    std::fs::write(
        &file,
        "Version 4\nSHEET 1 1880 680\n\
         FLAG 32 96 in\nFLAG 32 176 0\nFLAG 232 96 d\nFLAG 232 176 0\n\
         FLAG 432 96 in\nFLAG 432 176 0\nFLAG 632 96 d\nFLAG 632 160 0\n\
         FLAG 800 96 in\nFLAG 864 96 d\nFLAG 1000 96 in\nFLAG 1064 96 d\n\
         SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value 1\n\
         SYMBOL voltage 232 80 R0\nSYMATTR InstName V2\nSYMATTR Value 0.3\n\
         SYMBOL res 416 80 R0\nSYMATTR InstName R9\nSYMATTR Value {Rf}\n\
         SYMBOL diode 616 96 R0\nSYMATTR InstName D9\nSYMATTR Value DX\n\
         SYMBOL stage 832 96 R0\nSYMATTR InstName X1\n\
         SYMBOL stage 1032 96 R0\nSYMATTR InstName X2\nSYMATTR SpiceLine Rf=3k\n\
         TEXT 32 240 Left 2 !.op\\n.param Rf=10k\\n.model DX D(Is=1n)\n",
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut as_the_file_says)
        .expect("the schematic imports");
    std::fs::remove_dir_all(&folder).ok();

    let model = &app.state.model;
    assert!(model_files(&app).is_empty());
    let library = model.workspace.content.active_view.library.clone();
    let block = model
        .workspace
        .schematic_editor(&CellViewRef::new(&library, "stage", "schematic").key())
        .expect("the block's schematic");
    let notes = block
        .document()
        .design_notes
        .iter()
        .map(|note| (note.kind, note.text.as_str()))
        .collect::<Vec<_>>();
    use rspice_app_state::state::DesignNoteKind;
    assert_eq!(
        notes,
        [
            (
                DesignNoteKind::SpiceDirective,
                ".param Rf=1k\n.model DX D(Is=2n)"
            ),
            (DesignNoteKind::PlainText, ".tran 1m"),
        ]
    );

    run_the_active_plan(&mut app);
    for (source, expected) in [
        ("v1", 1.0 / 10e3 + 1.0 / 1e3 + 1.0 / 3e3),
        (
            "v2",
            (1e-9 + 2.0 * 2e-9) * ((0.3_f64 / 0.025_864_9).exp() - 1.0),
        ),
    ] {
        let current = source_current(&app, source);
        assert!(
            (current / expected - 1.0).abs() < 1e-3,
            "I({source}) = {current} against {expected}"
        );
    }
}

/// A drawing and a block in it may each place a symbol of one name with a
/// model of its own, and each cell runs its own. Two blocks that place one
/// alike share its cell, and so does the drawing imported a second time: only
/// the drawing itself is new then.
#[test]
fn drawings_that_call_different_cells_by_one_name_each_run_their_own() {
    let folder = drawing_folder();
    let write = |name: &str, text: &str| {
        std::fs::write(folder.join(name), text).expect("drawing file");
    };
    let pins = "PIN -32 0 LEFT 8\nPINATTR PinName IN\nPINATTR SpiceOrder 1\n\
                PIN 32 0 RIGHT 8\nPINATTR PinName OUT\nPINATTR SpiceOrder 2\n";
    let outline = "RECTANGLE Normal -32 -32 32 32\n";
    write(
        "part.asy",
        &format!(
            "Version 4\nSymbolType CELL\n{outline}SYMATTR Prefix X\nSYMATTR Value TWO\n{pins}"
        ),
    );
    write("two.lib", ".subckt TWO a b\nR1 a b 2k\n.ends TWO\n");
    write("five.lib", ".subckt FIVE a b\nR1 a b 5k\n.ends FIVE\n");
    let block = format!("Version 4\nSymbolType BLOCK\n{outline}{pins}");
    for name in ["left", "right"] {
        write(&format!("{name}.asy"), &block);
        write(
            &format!("{name}.asc"),
            "Version 4\nSHEET 1 880 680\nFLAG 0 96 IN\nIOPIN 0 96 In\n\
             FLAG 64 96 OUT\nIOPIN 64 96 Out\n\
             SYMBOL part 32 96 R0\nSYMATTR InstName X1\nSYMATTR Value FIVE\n\
             TEXT 0 240 Left 2 !.lib five.lib\n",
        );
    }
    write(
        "top.asc",
        "Version 4\nSHEET 1 1880 680\nFLAG 32 96 in\nFLAG 32 176 0\n\
         FLAG 200 96 in\nFLAG 264 96 0\nFLAG 400 96 in\nFLAG 464 96 0\n\
         FLAG 600 96 in\nFLAG 664 96 0\n\
         SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value 1\n\
         SYMBOL part 232 96 R0\nSYMATTR InstName X1\n\
         SYMBOL left 432 96 R0\nSYMATTR InstName X2\n\
         SYMBOL right 632 96 R0\nSYMATTR InstName X3\n\
         TEXT 32 240 Left 2 !.op\\n.lib two.lib\n",
    );
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let library = app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();
    let cells = |app: &RSpiceApp| {
        app.state
            .model
            .library_manager
            .get_library(&library)
            .expect("the design library")
            .cells
            .values()
            .map(|cell| cell.name.clone())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = cells(&app);
    let import = |app: &mut RSpiceApp| {
        import_foreign_schematic_file(
            app,
            &folder.join("top.asc"),
            ForeignTool::Ltspice,
            &mut as_the_file_says,
        )
        .expect("the schematic imports");
        run_the_active_plan(app);
        let current = v1_current(app);
        let expected = 1.0 / 2e3 + 2.0 / 5e3;
        assert!(
            (current / expected - 1.0).abs() < 1e-6,
            "{current} against {expected}"
        );
        cells(app)
    };
    let first = import(&mut app);
    assert_eq!(
        first.difference(&before).collect::<Vec<_>>(),
        ["left", "part", "part_2", "right", "top_2"]
    );
    let second = import(&mut app);
    assert_eq!(second.difference(&first).collect::<Vec<_>>(), ["top_3"]);
    std::fs::remove_dir_all(&folder).ok();
}

/// The project's model files, in the order a run reads them.
fn model_files(app: &RSpiceApp) -> Vec<String> {
    app.state
        .model
        .model_library_manager
        .lookup_order()
        .into_iter()
        .map(|library| library.name.clone())
        .collect()
}

/// The plan takes a directive block's analysis, and the rest of the block,
/// which the netlist carries as written, stays where the block stood as a
/// SPICE directive note: the sheet shows no second, inert copy of the
/// analysis the plan runs.
#[test]
fn a_directive_blocks_analysis_goes_to_the_plan_and_the_rest_is_a_spice_directive() {
    let folder = drawing_folder();
    let file = folder.join("lines.asc");
    std::fs::write(
        &file,
        "Version 4\nSHEET 1 880 680\n\
         SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         TEXT 32 240 Left 2 !.tran 1m\\nK1 L1 L2 1\n",
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut as_the_file_says)
        .expect("imports");
    std::fs::remove_dir_all(&folder).ok();
    let model = &app.state.model;
    let notes = model
        .schematic
        .document()
        .design_notes
        .iter()
        .map(|note| (note.kind, note.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [(
            rspice_app_state::state::DesignNoteKind::SpiceDirective,
            "K1 L1 L2 1"
        )]
    );
    let plan = model
        .sim_setup
        .stable_analysis_plan()
        .expect("the imported plan");
    assert!(
        plan.instances()
            .iter()
            .any(|instance| matches!(instance.draft(), AnalysisDraft::Transient(_))),
        "the plan still holds the analysis"
    );
}

/// An imported drawing's `.ic` is a SPICE directive note where its block
/// stood, and a run starts from it: the capacitor of an RC charging toward
/// 1 V through 1 kΩ starts the transient at the 0.3 V the drawing states and
/// reaches `1 - 0.7·exp(-1)` one time constant later.
#[test]
fn an_imported_initial_condition_starts_the_transient_where_it_says() {
    let folder = drawing_folder();
    let file = folder.join("charge.asc");
    std::fs::write(
        &file,
        "Version 4\nSHEET 1 880 680\n\
         WIRE 96 96 32 96\nWIRE 208 96 176 96\nWIRE 288 96 208 96\n\
         FLAG 32 176 0\nFLAG 208 160 0\nFLAG 288 96 out\n\
         SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value 1\n\
         SYMBOL res 192 80 R90\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         SYMBOL cap 192 96 R0\nSYMATTR InstName C1\nSYMATTR Value 1u\n\
         TEXT 32 240 Left 2 !.tran 0 1m 0 10u\\n.ic V(out)=0.3\n",
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut as_the_file_says)
        .expect("imports");
    std::fs::remove_dir_all(&folder).ok();
    let notes = app
        .state
        .model
        .schematic
        .document()
        .design_notes
        .iter()
        .map(|note| (note.kind, note.text.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        notes,
        [(
            rspice_app_state::state::DesignNoteKind::SpiceDirective,
            ".ic V(out)=0.3".to_owned()
        )]
    );

    run_the_active_plan(&mut app);
    let run = app.state.model.simulation.active_run().expect("a run");
    assert!(run.success, "{:?}", run.analyses);
    let wave = run
        .analyses
        .iter()
        .flat_map(|analysis| analysis.waveforms.iter())
        .find(|wave| wave.name.eq_ignore_ascii_case("V(out)"))
        .expect("the run saves V(out)");
    let times = wave.x.samples(..).collect::<Vec<f64>>();
    let volts = wave.y.samples(..).collect::<Vec<f64>>();
    assert!((volts[0] - 0.3).abs() < 1e-3, "starts at {}", volts[0]);
    let (end, at_end) = (times[times.len() - 1], volts[volts.len() - 1]);
    let charged = 1.0 - 0.7 * (-end / 1e-3).exp();
    assert!(
        (end - 1e-3).abs() < 1e-9 && (at_end - charged).abs() < 5e-3,
        "{at_end} V at {end} s, against {charged} V"
    );
}

/// A carried card that no directive block of the drawing stands for is
/// reported as not come across, never lost.
#[test]
fn a_carried_card_with_no_block_to_go_on_is_reported_not_lost() {
    let plan = plan_cards(vec![card(ForeignCardRole::Other, ".nodeset V(out)=0")]);
    assert_eq!(plan.directive_cards.len(), 1);
    let mut document = SchematicDocument::default();
    let blocks = [DirectiveBlock {
        note: None,
        position: Point::new(500, 500),
        cards: vec![".op".to_owned()],
    }];
    let mut notices = Vec::new();
    draw_directive_notes(
        &mut document,
        &blocks,
        plan.directive_cards,
        &[],
        "the sheet",
        &mut notices,
    );
    assert_eq!(
        notices,
        [(
            ForeignNoticeSeverity::Refusal,
            "`.nodeset V(out)=0` did not come across: it has no directive block on the sheet to go on."
                .to_owned()
        )]
    );
    assert!(document.design_notes.is_empty());
}

/// The notes and log lines of a drawing imported into an empty project.
fn imported_notes_and_log(
    name: &str,
    drawing: &str,
) -> (
    Vec<(rspice_app_state::state::DesignNoteKind, String)>,
    Vec<String>,
) {
    let folder = drawing_folder();
    let file = folder.join(name);
    std::fs::write(&file, drawing).expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut as_the_file_says)
        .expect("imports");
    std::fs::remove_dir_all(&folder).ok();
    let model = &app.state.model;
    let notes = model
        .schematic
        .document()
        .design_notes
        .iter()
        .map(|note| (note.kind, note.text.clone()))
        .collect();
    let log = model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect();
    (notes, log)
}

/// A steady-state option with no transient to hold it is still read as
/// LTspice reads it: the card stays with its block, as a SPICE directive
/// note, without the words that only say how LTspice writes its files.
#[test]
fn a_steady_state_option_with_no_transient_runs_from_its_blocks_note() {
    let (notes, log) = imported_notes_and_log(
        "steady.asc",
        "Version 4\nSHEET 1 880 680\n\
         SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         TEXT 32 240 Left 2 !.op\\n.options sstol=2m plotwinsize=0\n",
    );
    assert_eq!(
        notes,
        [(
            rspice_app_state::state::DesignNoteKind::SpiceDirective,
            ".options sstol=2m".to_owned()
        )]
    );
    assert!(
        log.iter()
            .any(|line| line == "`.options sstol=2m` runs from the SPICE directive on the sheet."),
        "{log:#?}"
    );
}

/// A directive block the drawing could not draw still runs: its cards stand
/// on a SPICE directive note of their own where the block stood, and a card
/// no note can hold says why it did not come across.
#[test]
fn a_block_the_drawing_could_not_draw_runs_from_a_note_of_its_own() {
    let (notes, log) = imported_notes_and_log(
        "undrawn.asc",
        "Version 4\nSHEET 1 880 680\n\
         SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         TEXT 32 240 Left 2 !.op\\n.nodeset V(out)=0.3\\n.ic V(out)=0.1\u{1}\n",
    );
    assert_eq!(
        notes,
        [(
            rspice_app_state::state::DesignNoteKind::SpiceDirective,
            ".nodeset V(out)=0.3".to_owned()
        )]
    );
    assert!(
        log.iter()
            .any(|line| line == "`.nodeset V(out)=0.3` runs from the SPICE directive on the sheet."),
        "{log:#?}"
    );
    assert!(
        log.iter().any(|line| line
            == "`.ic V(out)=0.1\u{1}` did not come across: Text contains an unsupported control character."),
        "{log:#?}"
    );
}

/// A card nothing will run and words left out of a card that came across
/// are counted among what did not come across, and Problems lists each, as
/// it lists a part with no symbol.
#[test]
fn a_card_left_as_text_and_words_left_out_are_counted_as_not_come_across() {
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;
    use rspice_app_workbench::workbench::state::workbench_session::ConsolePage;

    let folder = drawing_folder();
    let path = folder.join("fourier.asc");
    std::fs::write(
        &path,
        "Version 4\nSHEET 1 880 680\n\
         SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         TEXT 32 240 Left 2 !.tran 1m startup\n\
         TEXT 32 280 Left 2 !.four 1k V(out)\n",
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();

    let said =
        import_foreign_schematic_file(&mut app, &path, ForeignTool::Ltspice, &mut as_the_file_says)
            .expect("the drawing imports");
    std::fs::remove_dir_all(&folder).ok();
    let drawing = app.state.model.workspace.content.active_view.clone();
    assert_eq!(
        said,
        format!(
            "Imported LTspice schematic fourier.asc as {}: 1 part; its 1 analysis is the active test \u{201c}fourier\u{201d}. 2 items did not come across; Problems lists them.",
            drawing.display_path()
        )
    );
    assert_eq!(app.state.workbench.console_page, ConsolePage::Problems);
    let listed = listing(&app.state);
    let rows = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| row.message)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter()
            .any(|row| row.starts_with("`.tran 1m startup`: `startup`")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.starts_with("`.four 1k V(out)` stays on the sheet as text")),
        "{rows:?}"
    );
}

/// The import ends by saying on the status line what came across. A clean
/// import leaves the dock as it was; one that left something out says how
/// much and opens the Problems page, which lists each thing as a warning that
/// opens the drawing.
#[test]
fn an_import_says_what_came_across_and_problems_lists_what_did_not() {
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;
    use rspice_app_workbench::workbench::state::workbench_session::ConsolePage;

    let folder = drawing_folder();
    let clean = folder.join("clean.asc");
    std::fs::write(
        &clean,
        "Version 4\nSHEET 1 880 680\n\
         SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         SYMBOL res 128 64 R0\nSYMATTR InstName R2\nSYMATTR Value 2k\n\
         TEXT 32 240 Left 2 !.op\n",
    )
    .expect("schematic");
    let partial = folder.join("partial.asc");
    std::fs::write(
        &partial,
        "Version 4\nSHEET 1 880 680\n\
         SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         SYMBOL nosuchpart 128 64 R0\nSYMATTR InstName U1\n",
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();

    let said = import_foreign_schematic_file(
        &mut app,
        &clean,
        ForeignTool::Ltspice,
        &mut as_the_file_says,
    )
    .expect("the clean drawing imports");
    let drawing = app.state.model.workspace.content.active_view.clone();
    assert_eq!(
        said,
        format!(
            "Imported LTspice schematic clean.asc as {}: 2 parts; its 1 analysis is the active test \u{201c}clean\u{201d}.",
            drawing.display_path()
        )
    );
    assert_eq!(app.state.prompt_text(), Some(said.as_str()));
    assert!(
        !app.state.workbench.console_visible,
        "nothing to read there"
    );

    let said = import_foreign_schematic_file(
        &mut app,
        &partial,
        ForeignTool::Ltspice,
        &mut as_the_file_says,
    )
    .expect("the partial drawing imports");
    std::fs::remove_dir_all(&folder).ok();
    let drawing = app.state.model.workspace.content.active_view.clone();
    assert_eq!(
        said,
        format!(
            "Imported LTspice schematic partial.asc as {}: 2 parts. 1 item did not come across; Problems lists it.",
            drawing.display_path()
        )
    );
    assert_eq!(app.state.prompt_text(), Some(said.as_str()));
    let workbench = &app.state.workbench;
    assert!(workbench.console_visible);
    assert_eq!(workbench.console_page, ConsolePage::Problems);

    let listed = listing(&app.state);
    let rows = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| row.message)
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            "U1 (nosuchpart): no symbol file `nosuchpart.asy` was found beside the schematic or in LTspice's symbol library, so its pins are unknown; it is drawn as a box with no pins."
        ]
    );
    assert_eq!(listed.counts().warnings, 1);
    let batch = app
        .state
        .model
        .diagnostics
        .batches()
        .find(|batch| {
            batch.inputs
                == rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticInputs::Import {
                    subject: drawing.clone(),
                }
        })
        .expect("the rows are filed under the drawing the import made");
    // The row leads to the box U1 is drawn as, and selects it.
    let box_drawn = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.name == "U1")
        .expect("U1 is drawn as a box")
        .clone();
    assert!(
        matches!(
            &batch.records[0].route,
            Some(rspice_app_state::workbench::app_state::diagnostic_store::DiagnosticRoute::Anchor(
                rspice_app_state::diagnostics::LogAnchor::Schematic { cell_view, x, y, component, .. }
            )) if *cell_view == drawing
                && (*x, *y) == (box_drawn.pos.x, box_drawn.pos.y)
                && *component == Some(box_drawn.id)
        ),
        "{:?}",
        batch.records[0].route
    );
}

/// Two imported drawings, each with a test of its own, run as the project's
/// enabled tests: each run solves its own test's drawing, whichever drawing
/// is open and whichever is the project's top cell. A signal of the first
/// one's run, shown on the schematic from the second's drawing, opens the
/// drawing the run solved.
#[test]
fn the_enabled_tests_run_each_on_its_own_drawing() {
    use crate::workbench::commands::show_signal_in_its_occurrence;
    use rspice_app_results::workbench::commands::schematic_cross_probe::ShowSignalOnSchematic;

    let folder = drawing_folder();
    let drawings = [("one", 1e3), ("two", 4e3)];
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    for (name, resistance) in drawings {
        let file = folder.join(format!("{name}.asc"));
        std::fs::write(
            &file,
            format!(
                "Version 4\nSHEET 1 880 680\nWIRE 192 96 32 96\n\
                 FLAG 32 176 0\nFLAG 192 176 0\nFLAG 192 96 out\n\
                 SYMBOL voltage 32 80 R0\nSYMATTR InstName V1\nSYMATTR Value 2\n\
                 SYMBOL res 176 80 R0\nSYMATTR InstName R1\nSYMATTR Value {resistance}\n\
                 TEXT 32 240 Left 2 !.op\n"
            ),
        )
        .expect("schematic");
        import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut |_| {
            ImportAnswer::Project
        })
        .expect("the schematic imports");
    }
    std::fs::remove_dir_all(&folder).ok();
    let model = &app.state.model;
    assert_eq!(model.workspace.content.project.top_cell, "one");
    assert_eq!(model.workspace.content.active_view.cell, "two");
    let tests = drawings.map(|(name, _)| {
        let setup = &model.sim_setup;
        if setup.active_plan_name().as_str() == name {
            return setup.stable_analysis_plan().expect("a test is open").id();
        }
        setup
            .inactive_plans()
            .iter()
            .find(|plan| plan.name().as_str() == name)
            .unwrap_or_else(|| panic!("the drawing {name} brought a test"))
            .id()
    });

    app.simulation_controller
        .update(&mut app.state, &*app.export_workflow_io);
    app.simulation_controller
        .prepare_and_start_tests(&mut app.state, &tests)
        .expect("each test prepares on its own drawing");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let finished = |app: &RSpiceApp| {
        app.simulation_controller.active_campaign.is_none()
            && app
                .state
                .model
                .simulation
                .retained
                .runs
                .iter()
                .all(|run| run.lifecycle.is_terminal())
    };
    while !finished(&app) {
        assert!(
            std::time::Instant::now() < deadline,
            "the tests never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
        app.simulation_controller
            .update(&mut app.state, &*app.export_workflow_io);
    }

    for (test, (name, resistance)) in tests.into_iter().zip(drawings) {
        let runs = &app.state.model.simulation.retained.runs;
        let index = runs
            .iter()
            .position(|run| {
                run.prepared_receipt()
                    .is_some_and(|receipt| receipt.simulation_plan_id() == Some(test))
            })
            .unwrap_or_else(|| panic!("the test {name} ran"));
        assert!(app.state.model.simulation.select_run(index));
        let current = v1_current(&app);
        let expected = 2.0 / resistance;
        assert!(
            (current / expected - 1.0).abs() < 1e-6,
            "{name}: {current} against {expected}"
        );
    }

    let shown = app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .position(|run| {
            run.prepared_receipt()
                .is_some_and(|receipt| receipt.simulation_plan_id() == Some(tests[0]))
        })
        .expect("the first test ran");
    assert!(app.state.model.simulation.select_run(shown));
    show_signal_in_its_occurrence(
        &mut app.state,
        ShowSignalOnSchematic {
            signal: "V(out)".to_owned(),
            scope: rspice_app_state::state::InstancePath::root(),
            from: "V(out)".to_owned(),
        },
    );
    assert_eq!(app.state.model.workspace.content.active_view.cell, "one");
}

/// A drawing imported into a project that goes on simulating another design
/// asks before its analyses replace the active plan, naming both plans'
/// analyses. Kept, the active plan stays as it was and the drawing's plan
/// joins the project beside it; replaced, the drawing's plan is the one Run
/// runs. Either way the new plan simulates the drawing it came with, every
/// other plan goes on simulating its own, and the project's top cell stays.
/// A drawing the project adopts as its top cell asks nothing.
#[test]
fn an_import_asks_before_its_analyses_replace_the_active_plan() {
    let folder = drawing_folder();
    for (name, analysis) in [("one", ".op"), ("two", ".tran 1m"), ("three", ".tran 2m")] {
        std::fs::write(
            folder.join(format!("{name}.asc")),
            format!(
                "Version 4\nSHEET 1 880 680\n\
                 SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
                 TEXT 32 240 Left 2 !{analysis}\n"
            ),
        )
        .expect("schematic");
    }
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let analyses = |app: &RSpiceApp| {
        let setup = &app.state.model.sim_setup;
        let plan = setup.stable_analysis_plan().expect("the active plan");
        (
            setup.active_plan_name().to_string(),
            plan.instances()
                .iter()
                .map(|instance| instance.display_name().to_owned())
                .collect::<Vec<_>>(),
        )
    };
    let others = |app: &RSpiceApp| {
        app.state
            .model
            .sim_setup
            .inactive_plans()
            .iter()
            .map(|plan| plan.name().to_string())
            .collect::<Vec<_>>()
    };
    let simulated = |app: &RSpiceApp| app.state.model.plan_root_reference().cell;
    let beside = |app: &RSpiceApp| {
        app.state
            .model
            .sim_setup
            .inactive_plans()
            .iter()
            .map(|plan| {
                let cell = plan.design().cell.map(|cell| cell.cell.clone());
                (plan.name().to_string(), cell)
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let top = |app: &RSpiceApp| {
        app.state
            .model
            .workspace
            .content
            .simulation_root_reference()
            .cell
    };

    import_foreign_schematic_file(
        &mut app,
        &folder.join("one.asc"),
        ForeignTool::Ltspice,
        &mut |question| panic!("the project adopts the drawing, so nothing is asked: {question:?}"),
    )
    .expect("the first drawing imports");
    assert_eq!(
        analyses(&app),
        ("one".to_owned(), vec!["Operating point".to_owned()])
    );
    let library = app
        .state
        .model
        .workspace
        .content
        .active_view
        .library
        .clone();

    let mut asked = Vec::new();
    let said = import_foreign_schematic_file(
        &mut app,
        &folder.join("two.asc"),
        ForeignTool::Ltspice,
        &mut |question| {
            asked.push(question.clone());
            ImportAnswer::Project
        },
    )
    .expect("the second drawing imports");
    assert_eq!(
        asked,
        [ImportQuestion {
            topic: ImportTopic::ActiveTest,
            label: "The project runs",
            answers: [
                "The schematic's test".to_owned(),
                "\u{201c}one\u{201d}, as it does now".to_owned(),
            ],
            facts: format!(
                "The schematic's test runs Transient on the schematic. \u{201c}one\u{201d} runs \
                 Operating point on {library}/one/schematic. The project keeps both tests."
            ),
        }]
    );
    assert_eq!(
        analyses(&app),
        ("one".to_owned(), vec!["Operating point".to_owned()]),
        "the kept plan is the one Run runs"
    );
    assert_eq!(others(&app), ["Default test", "two"]);
    assert_eq!(
        simulated(&app),
        "one",
        "the kept plan runs the design it ran"
    );
    assert_eq!(beside(&app)["two"].as_deref(), Some("two"));
    assert!(
        said.ends_with(
            "1 part; its 1 analysis is the test \u{201c}two\u{201d}, and \u{201c}one\u{201d} stays active."
        ),
        "{said}"
    );

    import_foreign_schematic_file(
        &mut app,
        &folder.join("three.asc"),
        ForeignTool::Ltspice,
        &mut as_the_file_says,
    )
    .expect("the third drawing imports");
    std::fs::remove_dir_all(&folder).ok();
    assert_eq!(
        analyses(&app),
        ("three".to_owned(), vec!["Transient".to_owned()])
    );
    assert_eq!(
        simulated(&app),
        "three",
        "a replaced plan runs the drawing whose analyses it took"
    );
    assert_eq!(beside(&app)["one"].as_deref(), Some("one"));
    assert_eq!(beside(&app)["two"].as_deref(), Some("two"));
    assert_eq!(top(&app), "one", "no import changes the project's top cell");
    let mut kept = others(&app);
    kept.sort();
    assert_eq!(kept, ["Default test", "one", "two"]);
}

/// With no project open, importing a drawing makes a project named after its
/// file, as opening a netlist does, and the drawing is that project's top
/// cell. A file that does not read as a drawing leaves the landing as it was.
#[test]
fn an_import_with_no_project_open_makes_a_project_named_after_the_file() {
    let folder = drawing_folder();
    let file = folder.join("lowpass.asc");
    std::fs::write(
        &file,
        "Version 4\nSHEET 1 880 680\n\
         SYMBOL res 32 64 R0\nSYMATTR InstName R1\nSYMATTR Value 1k\n\
         TEXT 32 240 Left 2 !.op\n",
    )
    .expect("schematic");
    let broken = folder.join("broken.asc");
    std::fs::write(&broken, "Version 4\nFLAG 32 176\n").expect("file");
    let mut app = RSpiceApp::test_instance();
    app.state.close_project_session();
    assert!(!app.state.platform.project_lifecycle.is_open());

    import_foreign_schematic_file(
        &mut app,
        &broken,
        ForeignTool::Ltspice,
        &mut as_the_file_says,
    )
    .expect_err("a file that is no drawing is refused");
    assert!(
        !app.state.platform.project_lifecycle.is_open(),
        "the landing stays"
    );

    let said =
        import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut |question| {
            panic!("the new project adopts the drawing: {question:?}")
        })
        .expect("the drawing imports");
    std::fs::remove_dir_all(&folder).ok();
    assert!(app.state.platform.project_lifecycle.is_open());
    let content = &app.state.model.workspace.content;
    assert_eq!(content.project.display_name(), "lowpass");
    let drawing = content.active_view.clone();
    assert_eq!(drawing.cell, "lowpass");
    assert_eq!(content.simulation_root_reference(), drawing);
    assert_eq!(
        said,
        format!(
            "Imported LTspice schematic lowpass.asc as {}: 1 part; its 1 analysis is the active test \u{201c}lowpass\u{201d}.",
            drawing.display_path()
        )
    );
    assert_eq!(app.state.prompt_text(), Some(said.as_str()));
}

/// LTspice 26.1.1 and QSPICE read values past the sixth of an `EXP` source
/// differently, and both draw `mc()` anew at every `.step` point, so the
/// source program decides what the imported deck's cards mean.
#[test]
fn an_imported_drawing_states_the_program_its_deck_was_written_for() {
    let folder = drawing_folder();
    let file = folder.join("repeat.asc");
    std::fs::write(
        &file,
        "Version 4
SHEET 1 880 680
         SYMBOL res 32 64 R0
SYMATTR InstName R1
SYMATTR Value 1k
         TEXT 32 240 Left 2 !.tran 1m
",
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut as_the_file_says)
        .expect("imports");
    std::fs::remove_dir_all(&folder).ok();
    let card = app.state.model.sim_setup.options_block();
    assert!(card.contains("RSPICE_EXP_REPEAT=LTSPICE"), "{card}");
    assert!(card.contains("RSPICE_STATISTICS=SAMPLE"), "{card}");
    let deck = format!(
        "repeat
V1 a 0 EXP(0 1 0 1u 2u 1u 10u)
R1 a 0 1k
{card}
.tran 1u 12u
.end
"
    );
    rspice_core::Netlist::parse(&deck).expect("the engine reads the option");
    let native = rspice_simulation_contract::options::SimulationOptions::default();
    assert!(
        !native.to_spice_options(27.0).contains("RSPICE_"),
        "a native project keeps the engine's own readings"
    );
    let qspice = rspice_simulation_contract::options::SimulationOptions {
        source_simulator: rspice_simulation_contract::options::SourceSimulator::Qspice,
        ..native
    }
    .to_spice_options(27.0);
    assert!(qspice.contains("RSPICE_STATISTICS=SAMPLE"), "{qspice}");
    assert!(!qspice.contains("RSPICE_EXP_REPEAT"), "{qspice}");
}

/// A deck's `.ac` needs no `.op` of its own, and neither does a plan's AC
/// analysis: the import adds nothing beside it, and it checks clean alone.
#[test]
fn an_imported_ac_analysis_arrives_alone_and_needs_nothing_before_it() {
    let folder = drawing_folder();
    let file = folder.join("ac.asc");
    std::fs::write(
        &file,
        "Version 4
SHEET 1 880 680
         SYMBOL res 32 64 R0
SYMATTR InstName R1
SYMATTR Value 1k
         TEXT 32 240 Left 2 !.ac dec 10 1 1k
",
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut as_the_file_says)
        .expect("imports");
    std::fs::remove_dir_all(&folder).ok();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the imported plan");
    let [ac] = plan.instances() else {
        panic!("{:?}", plan.instances().len());
    };
    assert!(matches!(ac.draft(), AnalysisDraft::Ac(_)));
    assert!(ac.dependencies().is_empty());
    assert!(
        plan.validation_issues().is_empty(),
        "{:?}",
        plan.validation_issues()
    );
}

/// What a sheet paints, as text: every stroke and every run of lettering.
fn painted_sheet(state: &mut AppState) -> Vec<String> {
    let symbols = rspice_app_design::schematic::symbols::SymbolLibrary::load_embedded().ok();
    let ctx = egui::Context::default();
    ctx.set_os(egui::os::OperatingSystem::Nix);
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut output = None;
    for _ in 0..3 {
        let editor = &mut state.model.schematic.session.editor;
        editor.needs_fit = false;
        editor.needs_drawing_sheet_fit = false;
        editor.zoom = 2.0;
        editor.pan = (40.0, 40.0);
        let input = rspice_app_workbench::ui::raster::display_input(egui::vec2(1200.0, 900.0), 1.0);
        output = Some(ctx.run_headless(input, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    rspice_app_design::schematic::view::render_schematic_view(
                        ui,
                        &mut state.canvas_frame(),
                        symbols.as_ref(),
                    );
                });
        }));
    }
    fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, out)),
            egui::Shape::Text(text) => out.push(format!("{:?} {}", text.pos, text.galley.text())),
            egui::Shape::LineSegment { .. } | egui::Shape::Path(_) | egui::Shape::Circle(_) => {
                out.push(format!("{shape:?}"));
            }
            _ => {}
        }
    }
    let mut painted = Vec::new();
    for shape in output.expect("three frames").shapes {
        walk(&shape.shape, &mut painted);
    }
    painted
}

/// A saved project holds everything its imported sheet draws: with the drawing
/// and every symbol it read gone, the sheet paints the same.
#[test]
fn an_imported_sheet_draws_the_same_with_its_source_gone() {
    use crate::workbench::app::project_transactions::apply_loaded_project;
    use rspice_app_project::workbench::workflows::project_workflow::ProjectLoadOrigin;
    use rspice_app_state::state::ComponentType;

    let folder = drawing_folder();
    std::fs::write(
        folder.join("res.asy"),
        "Version 4\nSymbolType CELL\n\
         LINE Normal 16 16 16 32\nLINE Normal 16 80 16 96\nRECTANGLE Normal 4 32 28 80\n\
         ARC Normal 0 30 32 62 4 56 28 36\n\
         WINDOW 0 40 40 Left 2\nWINDOW 3 40 72 Left 2\n\
         SYMATTR Value R\nSYMATTR Prefix R\n\
         PIN 16 16 NONE 0\nPINATTR PinName A\nPINATTR SpiceOrder 1\n\
         PIN 16 96 NONE 0\nPINATTR PinName B\nPINATTR SpiceOrder 2\n",
    )
    .expect("symbol");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(
        &mut app,
        &folder.join("filter.asc"),
        ForeignTool::Ltspice,
        &mut as_the_file_says,
    )
    .expect("the schematic imports");
    let resistor = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.kind == ComponentType::Resistor)
        .expect("the resistor");
    assert!(resistor.can_swap_to_rspice_symbol(), "it draws its source");
    let before = painted_sheet(&mut app.state);
    assert!(before.len() > 4, "the sheet paints its part: {before:?}");

    let project = std::env::temp_dir().join(format!(
        "rspice-imported-sheet-{}-{}.rspiceproj",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos()
    ));
    assert!(app.state.save_project_to_path(&project), "it saves");
    std::fs::remove_dir_all(&folder).expect("the drawing is gone");
    let loaded = rspice_app_services::io::load_project_file(&project).expect("it reloads");

    let mut reopened = RSpiceApp::test_instance();
    assert!(apply_loaded_project(
        &mut reopened.state,
        loaded,
        ProjectLoadOrigin::BrowserImport("reopened.rspiceproj"),
    ));
    std::fs::remove_file(&project).ok();
    assert_eq!(painted_sheet(&mut reopened.state), before);
}

/// Imports `drawing` as `name`.asc and answers the sheet it lies on, and
/// whether everything drawn lies inside that sheet's drawing area and clear
/// of its title block.
fn import_onto_sheet(name: &str, drawing: &str) -> (String, bool, bool) {
    let folder = drawing_folder();
    let file = folder.join(format!("{name}.asc"));
    std::fs::write(&file, drawing).expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Ltspice, &mut as_the_file_says)
        .expect("imports");
    std::fs::remove_dir_all(&folder).ok();
    let model = &mut app.state.model;
    let sheet = model.active_drawing_sheet();
    let own = model.active_sheet_catalog().is_some();
    let (min_x, min_y, max_x, max_y) = model
        .frame_symbol_context()
        .content_bounds(model.schematic.document())
        .expect("something drawn");
    let area = sheet.geometry.drawing_area;
    let inside = f64::from(min_x) >= area.min_x
        && f64::from(min_y) >= area.min_y
        && f64::from(max_x) <= area.max_x
        && f64::from(max_y) <= area.max_y;
    let clear = sheet
        .geometry
        .title_block
        .is_none_or(|block| f64::from(max_x) < block.min_x || f64::from(max_y) < block.min_y);
    let pins_on_grid = model
        .schematic
        .document()
        .components
        .iter()
        .flat_map(|part| part.terminal_positions())
        .all(|(_, point)| point.x % 10 == 0 && point.y % 10 == 0);
    assert!(pins_on_grid);
    (
        format!(
            "{} {}",
            sheet.format.authored_size.label(),
            sheet.format.orientation.label()
        ) + if own { " (own)" } else { "" },
        inside,
        clear,
    )
}

#[test]
fn an_imported_drawing_lies_inside_the_smallest_sheet_that_holds_it() {
    // Far from the origin, and small: the project's A4 sheet holds it.
    let small = "Version 4
SHEET 1 880 680
         WIRE -3984 -3008 -4096 -3008
FLAG -4096 -2928 0
FLAG -3984 -2928 0
         SYMBOL voltage -4096 -3024 R0
SYMATTR InstName V1
SYMATTR Value 1
         SYMBOL res -4000 -3024 R0
SYMATTR InstName R1
SYMATTR Value 1k
";
    assert_eq!(
        import_onto_sheet("small", small),
        ("ISO A4 landscape".to_owned(), true, true)
    );
    // Two parts 2400 units apart need more than A4 and A3 hold.
    let wide = "Version 4
SHEET 1 880 680
         WIRE 2416 0 0 0
FLAG 0 80 0
FLAG 2416 80 0
         SYMBOL voltage 0 -16 R0
SYMATTR InstName V1
SYMATTR Value 1
         SYMBOL res 2400 -16 R0
SYMATTR InstName R1
SYMATTR Value 1k
";
    let (sheet, inside, clear) = import_onto_sheet("wide", wide);
    assert!(sheet.ends_with("landscape (own)"), "{sheet}");
    assert!(
        !sheet.starts_with("ISO A4") && !sheet.starts_with("ISO A3"),
        "{sheet}"
    );
    assert!(inside && clear, "{sheet}");
}

/// A QSPICE drawing, as Import QSPICE schematic… reads the file the reader
/// picks, lands as an LTspice one does: its cell is the project's top, with
/// its parts on the sheet, and its transient is the active plan's.
#[test]
fn an_imported_qspice_schematic_is_the_project_s_cell_and_plan() {
    use rspice_app_state::state::ComponentType;

    // QSPICE writes its guillemets as single bytes after its own header.
    let drawing = "«schematic
  «component (0,0) 0 0
    «symbol V
      «type: V»
      «text (100,150) 1 7 0 0x1000000 -1 -1 \"V1\"»
      «text (100,-150) 1 7 0 0x1000000 -1 -1 \"SINE(0 1 1K)\"»
      «pin (0,200) (0,0) 1 0 0 0x1000000 -1 \"+\"»
      «pin (0,-200) (0,0) 1 0 0 0x1000000 -1 \"-\"»
    »
  »
  «component (600,400) 2 0
    «symbol R
      «type: R»
      «text (100,150) 1 7 0 0x1000000 -1 -1 \"R1\"»
      «text (100,-150) 1 7 0 0x1000000 -1 -1 \"1K\"»
      «pin (0,200) (0,0) 1 0 0 0x1000000 -1 \"1\"»
      «pin (0,-200) (0,0) 1 0 0 0x1000000 -1 \"2\"»
    »
  »
  «net (0,-400) 1 13 0 \"GND\"»
  «net (1000,400) 1 7 0 \"GND\"»
  «wire (0,-200) (0,-400) \"GND\"»
  «wire (0,200) (0,400) \"in\"»
  «wire (0,400) (400,400) \"in\"»
  «wire (800,400) (1000,400) \"GND\"»
  «text (0,-900) 0.8 7 0 0x1000000 -1 -1 \".tran 3m\"»
»
";
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xDB];
    for character in drawing.chars() {
        match character {
            '«' => bytes.push(0xAB),
            '»' => bytes.push(0xBB),
            other => bytes.extend_from_slice(other.to_string().as_bytes()),
        }
    }
    let folder = drawing_folder();
    let file = folder.join("divider.qsch");
    std::fs::write(&file, bytes).expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();

    let said =
        import_foreign_schematic_file(&mut app, &file, ForeignTool::Qspice, &mut as_the_file_says)
            .expect("the schematic imports");
    let _ = std::fs::remove_dir_all(&folder);

    assert!(said.contains("QSPICE"), "{said}");
    let model = &app.state.model;
    assert_eq!(model.workspace.content.project.top_cell, "divider");
    assert_eq!(model.workspace.content.active_view.cell, "divider");
    // Each GND net flag is a ground part; the sine source is RSpice's.
    let mut parts = model
        .schematic
        .document()
        .components
        .iter()
        .map(|part| (part.kind, part.name.as_str()))
        .collect::<Vec<_>>();
    parts.sort_by_key(|(_, name)| *name);
    let grounds = parts
        .iter()
        .filter(|(kind, _)| *kind == ComponentType::Ground)
        .count();
    parts.retain(|(kind, _)| *kind != ComponentType::Ground);
    assert_eq!(grounds, 2);
    assert_eq!(
        parts,
        [
            (ComponentType::Resistor, "R1"),
            (ComponentType::VoltageSourceSin, "V1")
        ]
    );
    let plan = model
        .sim_setup
        .stable_analysis_plan()
        .expect("the imported plan");
    let [instance] = plan.instances() else {
        panic!("one analysis, not {}", plan.instances().len());
    };
    let AnalysisDraft::Transient(tran) = instance.draft() else {
        panic!("a transient analysis");
    };
    assert_eq!(tran.stop.as_str(), "3m");
}

/// A KiCad schematic imports through the same route as the others: a cell
/// named after the file, its parts on the sheet, its `.tran` the plan, run
/// as ngspice runs it.
#[test]
fn a_kicad_schematic_imports_as_a_cell_and_a_plan_run_as_ngspice_runs_it() {
    let folder = drawing_folder();
    let file = folder.join("divider.kicad_sch");
    std::fs::write(
        &file,
        r##"(kicad_sch (version 20250114) (generator "eeschema") (paper "A4")
	(lib_symbols
		(symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
			(property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
			(symbol "R_0_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "R_1_1"
				(pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))
				(pin passive line (at 0 -3.81 90) (length 1.27) (name "~") (number "2"))))
		(symbol "power:GND" (power)
			(property "Value" "GND" (at 0 -3.81 0) (effects (font (size 1.27 1.27))))
			(symbol "GND_1_1" (pin power_in line (at 0 0 270) (length 0) (hide yes) (name "GND") (number "1")))))
	(symbol (lib_id "Device:R") (at 101.6 50.8 0) (unit 1)
		(property "Reference" "R1" (at 104 50 0) (effects (font (size 1.27 1.27))))
		(property "Value" "1k" (at 104 52 0) (effects (font (size 1.27 1.27)))))
	(symbol (lib_id "power:GND") (at 101.6 54.61 0) (unit 1)
		(property "Reference" "#PWR01" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(property "Value" "GND" (at 0 0 0) (effects (font (size 1.27 1.27)))))
	(label "top" (at 101.6 46.99 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
	(text ".tran 1u 1m" (at 20.32 20.32 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
)"##,
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    let summary =
        import_foreign_schematic_file(&mut app, &file, ForeignTool::Kicad, &mut as_the_file_says)
            .expect("the schematic imports");
    std::fs::remove_dir_all(&folder).ok();
    assert!(
        summary.contains("KiCad schematic divider.kicad_sch"),
        "{summary}"
    );
    // The resistor and the ground the power symbol stands for.
    assert!(summary.contains("2 parts"), "{summary}");
    let model = &app.state.model;
    assert_eq!(model.workspace.content.active_view.cell, "divider");
    let plan = model
        .sim_setup
        .stable_analysis_plan()
        .expect("the imported plan");
    let [instance] = plan.instances() else {
        panic!("one analysis, not {}", plan.instances().len());
    };
    assert!(matches!(instance.draft(), AnalysisDraft::Transient(_)));
    assert_eq!(
        model.sim_setup.options.compatibility,
        rspice_simulation_contract::options::SimulationCompatibility::Ngspice
    );
}

/// A KiCad text box's ngspice control script never reaches the deck: RSpice
/// runs no control scripts, so the block stays on the sheet as plain text and
/// Problems names it once, while the `.options` beside it still sets the plan.
#[test]
fn a_kicad_control_block_stays_text_and_is_named_once_as_not_come_across() {
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;

    let folder = drawing_folder();
    let file = folder.join("scripted.kicad_sch");
    std::fs::write(
        &file,
        r##"(kicad_sch (version 20250114) (generator "eeschema") (paper "A4")
	(lib_symbols
		(symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
			(property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
			(symbol "R_0_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "R_1_1"
				(pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))
				(pin passive line (at 0 -3.81 90) (length 1.27) (name "~") (number "2")))))
	(symbol (lib_id "Device:R") (at 101.6 50.8 0) (unit 1)
		(property "Reference" "R1" (at 104 50 0) (effects (font (size 1.27 1.27))))
		(property "Value" "1k" (at 104 52 0) (effects (font (size 1.27 1.27)))))
	(text ".tran 1u 1m" (at 20.32 20.32 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
	(text_box ".options reltol=1m\n.control\nversion\n.endc" (exclude_from_sim no) (at 20.32 30.48 0) (size 20 12)
		(margins 1.143 1.143 1.143 1.143) (stroke (width 0) (type default)) (fill (type none))
		(effects (font (size 1.524 1.524)) (justify left top)))
)"##,
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Kicad, &mut as_the_file_says)
        .expect("the schematic imports");
    std::fs::remove_dir_all(&folder).ok();

    let model = &app.state.model;
    assert_eq!(model.sim_setup.options.reltol, 1e-3);
    let notes = model
        .schematic
        .document()
        .design_notes
        .iter()
        .map(|note| (note.kind, note.text.as_str()))
        .collect::<Vec<_>>();
    assert!(
        notes.contains(&(
            rspice_app_state::state::DesignNoteKind::PlainText,
            ".control\nversion\n.endc"
        )),
        "{notes:?}"
    );
    assert!(
        !notes
            .iter()
            .any(|(kind, _)| *kind == rspice_app_state::state::DesignNoteKind::SpiceDirective),
        "{notes:?}"
    );
    let listed = listing(&app.state);
    let rows = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| row.message)
        .filter(|row| row.contains("control"))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        ["`.control … .endc` stays on the sheet as text: RSpice runs no control scripts."]
    );
}

/// A KiCad drawing is drawn on the paper it states, where KiCad put it on
/// that paper, in RSpice's ISO block lettering its title; the project takes
/// its revision, date and company, and its comments are listed as not come
/// across.
#[test]
fn a_kicad_schematic_keeps_its_paper_place_and_title_block() {
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;
    use rspice_design_model::design_management::DrawingSheetTitleBlockTemplate;

    let folder = drawing_folder();
    let file = folder.join("titled.kicad_sch");
    std::fs::write(
        &file,
        r##"(kicad_sch (version 20250114) (generator "eeschema") (paper "A3")
	(title_block (title "Divider") (date "Sun 22 Mar 2015") (rev "2") (company "Acme")
		(comment 1 "Simulation demo"))
	(lib_symbols
		(symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
			(symbol "R_0_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "R_1_1"
				(pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))
				(pin passive line (at 0 -3.81 90) (length 1.27) (name "~") (number "2")))))
	(symbol (lib_id "Device:R") (at 101.6 50.8 0) (unit 1)
		(property "Reference" "R1" (at 104 50 0) (effects (font (size 1.27 1.27))))
		(property "Value" "1k" (at 104 52 0) (effects (font (size 1.27 1.27)))))
	(label "top" (at 101.6 46.99 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
	(label "bottom" (at 101.6 54.61 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
)"##,
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Kicad, &mut as_the_file_says)
        .expect("the schematic imports");
    std::fs::remove_dir_all(&folder).ok();
    let model = &mut app.state.model;
    let sheet = model.active_drawing_sheet();
    assert_eq!(sheet.format.authored_size.label(), "ISO A3");
    assert_eq!(sheet.format.orientation.label(), "landscape");
    assert_eq!(
        sheet.format.title_block.template,
        DrawingSheetTitleBlockTemplate::Standard
    );
    assert_eq!(
        sheet.format.title_block.fields[&DrawingSheetTitleFieldId::SheetTitle].value,
        "Divider"
    );
    // KiCad's 101.6 mm, 46.99 mm from the paper's corner, 1.6 % nearer it.
    let top = model
        .schematic
        .document()
        .net_labels
        .iter()
        .find(|label| label.name == "top")
        .expect("the label");
    let (x, y) = sheet
        .geometry
        .world_to_sheet_mm(f64::from(top.pos.x), f64::from(top.pos.y));
    assert_eq!((x, y), (100.0, 46.25));
    let settings = model
        .workspace
        .content
        .design_management
        .drawing_sheet_settings();
    assert_eq!(settings.document_control.revision, "2");
    assert_eq!(settings.document_control.revision_date_utc, "2015-03-22");
    assert_eq!(
        settings.title_block_field_values[&DrawingSheetTitleFieldId::Organization],
        "Acme"
    );
    let listed = listing(&app.state);
    let rows = (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| row.message)
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            "The title block's comments did not come across: RSpice's title block has no comment lines."
        ]
    );
}

/// A KiCad sheet used twice is one cell, its ports named by its
/// hierarchical labels, placed once per sheet and named by KiCad's sheet
/// name. Its parts take the designators KiCad gives them in the first copy;
/// the other copy's parts are named by its path, and the log says which
/// designator KiCad gives each.
#[test]
fn a_kicad_sheet_used_twice_is_one_cell_placed_per_sheet() {
    let folder = drawing_folder();
    let resistor = r##"(symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
			(symbol "R_0_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "R_1_1"
				(pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))
				(pin passive line (at 0 -3.81 90) (length 1.27) (name "~") (number "2"))))"##;
    let sheet = |name: &str, uuid: &str, y: f64| {
        format!(
            r##"(sheet (at 100 {y}) (size 15 10) (stroke (width 0.1524) (type solid)) (fill (color 0 0 0 0))
		(uuid "{uuid}")
		(property "Sheetname" "{name}" (at 100 {top} 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
		(property "Sheetfile" "amp.kicad_sch" (at 100 {bottom} 0) (effects (font (size 1.27 1.27)) (justify left top)))
		(pin "in" input (at 100 {pin} 180) (effects (font (size 1.27 1.27)) (justify left)))
		(pin "out" output (at 115 {pin} 0) (effects (font (size 1.27 1.27)) (justify right))))"##,
            top = y - 0.7,
            bottom = y + 10.6,
            pin = y + 5.08,
        )
    };
    std::fs::write(
        folder.join("top.kicad_sch"),
        format!(
            r##"(kicad_sch (version 20250114) (generator "eeschema") (uuid "root") (paper "A4")
	(lib_symbols)
	{}
	{}
	(label "a" (at 100 55.08 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
	(label "b" (at 115 55.08 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
	(label "b" (at 100 85.08 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
	(label "c" (at 115 85.08 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
)"##,
            sheet("amp1", "one", 50.0),
            sheet("amp2", "two", 80.0)
        ),
    )
    .expect("top sheet");
    std::fs::write(
        folder.join("amp.kicad_sch"),
        format!(
            r##"(kicad_sch (version 20250114) (generator "eeschema") (uuid "child") (paper "A4")
	(lib_symbols {resistor})
	(symbol (lib_id "Device:R") (at 50.8 50.8 0) (unit 1)
		(property "Reference" "R?" (at 53 50 0) (effects (font (size 1.27 1.27))))
		(property "Value" "1k" (at 53 52 0) (effects (font (size 1.27 1.27))))
		(instances (project "top"
			(path "/root/one" (reference "R101") (unit 1))
			(path "/root/two" (reference "R201") (unit 1)))))
	(hierarchical_label "in" (shape input) (at 50.8 46.99 180) (effects (font (size 1.27 1.27)) (justify right)))
	(hierarchical_label "out" (shape output) (at 50.8 54.61 0) (effects (font (size 1.27 1.27)) (justify left)))
	(text ".param rx=1k\n.model DX D(Is=1n)" (at 20.32 20.32 0) (effects (font (size 1.27 1.27)) (justify left bottom)))
)"##
        ),
    )
    .expect("child sheet");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(
        &mut app,
        &folder.join("top.kicad_sch"),
        ForeignTool::Kicad,
        &mut as_the_file_says,
    )
    .expect("the schematic imports");
    std::fs::remove_dir_all(&folder).ok();
    let model = &app.state.model;
    let library = model.workspace.content.active_view.library.clone();
    let blocks = model
        .schematic
        .document()
        .components
        .iter()
        .filter_map(|part| {
            let cell = part.library_cell.as_ref()?;
            Some((part.name.clone(), cell.cell.clone()))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        blocks,
        [
            ("amp1".to_owned(), "amp".to_owned()),
            ("amp2".to_owned(), "amp".to_owned())
        ]
    );
    let child = model
        .workspace
        .schematic_editor(&CellViewRef::new(&library, "amp", "schematic").key())
        .expect("the sheet's schematic");
    // KiCad reads the text of every sheet for the whole design, so the
    // child's model runs from a note on the top sheet.
    let notes = |document: &SchematicDocument| {
        document
            .design_notes
            .iter()
            .map(|note| (note.kind, note.text.clone()))
            .collect::<Vec<_>>()
    };
    use rspice_app_state::state::DesignNoteKind;
    assert_eq!(
        notes(model.schematic.document()),
        [(
            DesignNoteKind::SpiceDirective,
            ".model DX D(Is=1n)".to_owned()
        )]
    );
    assert_eq!(
        notes(child.document()),
        [(
            DesignNoteKind::PlainText,
            ".param rx=1k\n.model DX D(Is=1n)".to_owned()
        )]
    );
    let mut parts = child
        .document()
        .components
        .iter()
        .map(|part| (part.name.clone(), part.value.clone()))
        .collect::<Vec<_>>();
    parts.sort();
    assert_eq!(
        parts,
        [
            ("P1".to_owned(), "in".to_owned()),
            ("P2".to_owned(), "out".to_owned()),
            ("R101".to_owned(), "1k".to_owned())
        ]
    );
    let log = model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    assert!(
        log.iter().any(|message| message
            == "Sheet amp2 places amp.kicad_sch again, so RSpice names its parts amp2/R101, where KiCad letters R201."),
        "{log:#?}"
    );
}

/// A KiCad part drawn in units is one part with every pin. U2 has both
/// amplifiers on the top sheet, the second turned, and its supply unit
/// nowhere. U1 has its second amplifier and its supply on another sheet,
/// where it meets ground, a global net, the sheet's own pin, and a net whose
/// name is another net's on the top sheet.
#[test]
fn a_kicad_part_in_units_is_one_part_whichever_sheets_draw_them() {
    let folder = drawing_folder();
    let pin = |x: f64, y: f64, angle: i32, name: &str, number: u32| {
        format!(
            r##"(pin passive line (at {x} {y} {angle}) (length 2.54) (name "{name}") (number "{number}"))"##
        )
    };
    let amplifier = |unit: u32, [out, minus, plus]: [u32; 3]| {
        format!(
            r##"(symbol "DUAL_{unit}_1" (polyline (pts (xy -5.08 5.08) (xy 5.08 0) (xy -5.08 -5.08) (xy -5.08 5.08)) (stroke (width 0.254) (type default)) (fill (type background))) {} {} {})"##,
            pin(7.62, 0.0, 180, "~", out),
            pin(-7.62, -2.54, 0, "-", minus),
            pin(-7.62, 2.54, 0, "+", plus),
        )
    };
    let library = format!(
        r##"(lib_symbols
	(symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
		(symbol "R_1_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none)))
			{} {}))
	(symbol "Amp:DUAL" (pin_names (offset 0.127))
		{} {}
		(symbol "DUAL_3_1" {} {})))"##,
        pin(0.0, 5.08, 270, "~", 1),
        pin(0.0, -5.08, 90, "~", 2),
        amplifier(1, [1, 2, 3]),
        amplifier(2, [7, 6, 5]),
        pin(0.0, 7.62, 270, "V+", 8),
        pin(0.0, -7.62, 90, "V-", 4),
    );
    let placed = |lib: &str, name: &str, value: &str, at: &str, unit: u32, fields: &str| {
        format!(
            r##"(symbol (lib_id "{lib}") (at {at}) (unit {unit})
		(property "Reference" "{name}" (at 0 0 0) (effects (font (size 1.27 1.27))))
		(property "Value" "{value}" (at 0 2.54 0) (effects (font (size 1.27 1.27)))) {fields})"##
        )
    };
    let two = |name: &str, value: &str, at: &str| placed("Device:R", name, value, at, 1, "");
    let model = r##"(property "Sim.Library" "dual.lib" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
		(property "Sim.Name" "DUAL" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"##;
    let amp = |name: &str, at: &str, unit: u32| placed("Amp:DUAL", name, "DUAL", at, unit, model);
    let label = |kind: &str, name: &str, x: f64, y: f64| {
        format!(
            r##"({kind} "{name}" (shape input) (at {x} {y} 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"##
        )
    };
    let drawing = |uuid: &str, items: &[String]| {
        format!(
            r##"(kicad_sch (version 20250114) (generator "eeschema") (uuid "{uuid}") (paper "A3") {library}
	{})"##,
            items.join("\n\t")
        )
    };
    let write = |name: &str, text: String| std::fs::write(folder.join(name), text).expect(name);
    write(
        "top.kicad_sch",
        drawing(
            "root",
            &[
                two("V1", "1", "50.8 50.8 0"),
                label("label", "a", 50.8, 45.72),
                label("label", "0", 50.8, 55.88),
                two("V2", "5", "50.8 101.6 0"),
                label("global_label", "VCC", 50.8, 96.52),
                label("label", "0", 50.8, 106.68),
                two("R1", "1k", "76.2 101.6 0"),
                label("label", "a", 76.2, 96.52),
                label("label", "res", 76.2, 106.68),
                amp("U1", "101.6 50.8 0", 1),
                label("label", "a", 93.98, 48.26),
                label("label", "0", 93.98, 53.34),
                label("label", "mid", 109.22, 50.8),
                amp("U2", "101.6 127 0", 1),
                label("label", "a", 93.98, 124.46),
                label("label", "0", 93.98, 129.54),
                label("label", "k", 109.22, 127.0),
                amp("U2", "152.4 127 90", 2),
                label("label", "k", 149.86, 134.62),
                label("label", "0", 154.94, 134.62),
                label("label", "n", 152.4, 119.38),
                r##"(sheet (at 152.4 45.72) (size 15.24 10.16) (stroke (width 0.1524) (type solid)) (fill (color 0 0 0 0)) (uuid "one")
		(property "Sheetname" "rest" (at 152.4 45 0) (effects (font (size 1.27 1.27))))
		(property "Sheetfile" "rest.kicad_sch" (at 152.4 57 0) (effects (font (size 1.27 1.27))))
		(pin "in" input (at 152.4 50.8 180) (effects (font (size 1.27 1.27)))))"##
                    .to_owned(),
                label("label", "mid", 152.4, 50.8),
                r##"(text ".op" (at 20.32 20.32 0) (effects (font (size 1.27 1.27)) (justify left bottom)))"##
                    .to_owned(),
            ],
        ),
    );
    write(
        "rest.kicad_sch",
        drawing(
            "child",
            &[
                amp("U1", "101.6 50.8 0", 2),
                label("hierarchical_label", "in", 93.98, 48.26),
                label("label", "0", 93.98, 53.34),
                label("label", "res", 109.22, 50.8),
                amp("U1", "101.6 101.6 0", 3),
                label("global_label", "VCC", 101.6, 93.98),
                label("label", "0", 101.6, 109.22),
            ],
        ),
    );
    write(
        "dual.lib",
        ".subckt DUAL 1 2 3 4 5 6 7 8\nE1 1 0 3 2 2\nE2 7 0 5 6 3\nR1 8 4 1k\nR2 4 0 1meg\n.ends\n"
            .to_owned(),
    );
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(
        &mut app,
        &folder.join("top.kicad_sch"),
        ForeignTool::Kicad,
        &mut as_the_file_says,
    )
    .expect("the schematic imports");
    let document = app.state.model.schematic.document();
    let amplifiers = document
        .components
        .iter()
        .filter(|part| part.name.starts_with(['U', 'X']))
        .map(|part| part.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(amplifiers, ["U1", "U2"]);
    let log = app
        .state
        .model
        .log_buffer
        .entries()
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    for said in [
        "U1 is one part drawn in units on several sheets. This sheet carries it, and global nets join it to units B and C on \u{201c}rest.kicad_sch\u{201d}.",
        "U2: this sheet does not draw unit C. A box beside the part shows pins 4 and 8, connected to nothing.",
    ] {
        assert!(log.iter().any(|message| message == said), "{log:#?}");
    }

    run_the_active_plan(&mut app);
    std::fs::remove_dir_all(&folder).ok();
    let run = app.state.model.simulation.active_run().expect("a run");
    assert!(run.success, "{:?}", run.analyses);
    let op = run
        .analyses
        .iter()
        .find_map(|analysis| analysis.dc_op.as_ref())
        .expect("the run retained its operating point");
    // A net of the whole design ends in `!` in a result.
    let volts = |net: &str| {
        op.node_voltages
            .iter()
            .find(|value| {
                value
                    .name
                    .replace('!', "")
                    .eq_ignore_ascii_case(&format!("V({net})"))
            })
            .unwrap_or_else(|| panic!("no {net} in {:?}", op.node_voltages))
            .value
    };
    for (net, expected) in [("k", 2.0), ("n", 6.0), ("mid", 2.0), ("U1_7", 6.0)] {
        let solved = volts(net);
        assert!((solved - expected).abs() < 1e-6, "V({net}) = {solved}");
    }
    let supply = source_current(&app, "v2");
    assert!((supply - 5e-3).abs() < 1e-8, "V2 gives {supply} A");
}

/// An imported drawing opens framed whole: every part's name and value is
/// on the canvas, the value that runs right of the last part included, and
/// the drawing fills the canvas rather than standing small on its paper.
#[test]
fn an_imported_drawing_opens_framed_whole_with_its_lettering() {
    let folder = drawing_folder();
    let file = folder.join("pair.kicad_sch");
    std::fs::write(
        &file,
        r##"(kicad_sch (version 20250114) (generator "eeschema") (paper "A4")
	(lib_symbols
		(symbol "Device:R" (pin_numbers (hide yes)) (pin_names (offset 0) (hide yes))
			(property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
			(symbol "R_0_1" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none))))
			(symbol "R_1_1"
				(pin passive line (at 0 3.81 270) (length 1.27) (name "~") (number "1"))
				(pin passive line (at 0 -3.81 90) (length 1.27) (name "~") (number "2")))))
	(symbol (lib_id "Device:R") (at 101.6 50.8 0) (unit 1)
		(property "Reference" "R1" (at 104.14 49.53 0) (effects (font (size 1.27 1.27)) (justify left)))
		(property "Value" "1k" (at 104.14 52.07 0) (effects (font (size 1.27 1.27)) (justify left))))
	(symbol (lib_id "Device:R") (at 127 50.8 0) (unit 1)
		(property "Reference" "R2" (at 129.54 49.53 0) (effects (font (size 1.27 1.27)) (justify left)))
		(property "Value" "100k" (at 129.54 52.07 0) (effects (font (size 1.27 1.27)) (justify left))))
	(wire (pts (xy 101.6 46.99) (xy 127 46.99)))
	(wire (pts (xy 101.6 54.61) (xy 127 54.61)))
)"##,
    )
    .expect("schematic");
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    import_foreign_schematic_file(&mut app, &file, ForeignTool::Kicad, &mut as_the_file_says)
        .expect("the schematic imports");
    std::fs::remove_dir_all(&folder).ok();

    let canvas = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1_200.0, 800.0));
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut output = None;
    for time in [0.0, 1.0] {
        output = Some(ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(canvas),
                time: Some(time),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        rspice_app_design::schematic::view::render_schematic_view(
                            ui,
                            &mut app.state.canvas_frame(),
                            None,
                        );
                    });
            },
        ));
    }
    let output = output.expect("a frame");
    let mut painted = std::collections::HashMap::new();
    for clipped in &output.shapes {
        if let egui::Shape::Text(text) = &clipped.shape {
            painted.insert(text.galley.text().to_owned(), text.visual_bounding_rect());
        }
    }
    let lettered = ["R1", "1k", "R2", "100k"].map(|text| {
        let rect = *painted
            .get(text)
            .unwrap_or_else(|| panic!("{text} is lettered: {:?}", painted.keys()));
        assert!(
            canvas.contains_rect(rect),
            "{text} {rect:?} is on the canvas"
        );
        rect
    });
    let span = lettered[3].max.x - lettered[0].min.x;
    assert!(
        span > 0.4 * canvas.width(),
        "the drawing fills the canvas, not a corner of its paper: {span}"
    );
}
