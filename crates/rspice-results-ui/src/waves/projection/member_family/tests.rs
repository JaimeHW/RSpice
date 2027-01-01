use std::collections::HashSet;

use rspice_results::analysis_type::AnalysisType;
use rspice_results::provenance::AnalysisResultProvenance;
use rspice_results::run::{ExecutionTarget, SimulationRun};
use rspice_results::waveform::SharedWaveformValues;
use rspice_ui_kit::tokens::Tokens;
use rspice_vocabulary::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};

use super::*;
use crate::waves::{ProjectionOptions, StripModel, build_models};

/// One trial's transient: its own time grid and its own `V(out)`.
fn trial(id: u64, index: usize, time: Vec<f64>, out: Vec<f64>) -> AnalysisResult<RetainedTrace> {
    let provenance = AnalysisResultProvenance::new(
        AnalysisInstanceId::new(),
        ObjectRevision::INITIAL,
        ContentDigest::from_bytes([7; 32]),
        Vec::new(),
    )
    .unwrap()
    .with_family_member(Some(AnalysisResultFamilyMember::MonteCarloTrial { index }))
    .unwrap();
    AnalysisResult::new(
        id,
        AnalysisType::Transient,
        format!("Transient · trial {}", index + 1),
        0.0,
    )
    .with_waveforms(vec![RetainedTrace::new("V(out)", time, out, "")])
    .with_provenance(provenance)
}

fn models(
    run: &SimulationRun<AnalysisResult<RetainedTrace>>,
    hidden: &HiddenFamilyTraces,
) -> Vec<StripModel> {
    models_in(run, hidden, &Tokens::default())
}

fn models_in(
    run: &SimulationRun<AnalysisResult<RetainedTrace>>,
    hidden: &HiddenFamilyTraces,
    tokens: &Tokens,
) -> Vec<StripModel> {
    build_models(
        &[run],
        &mut DerivedSeries::default(),
        tokens,
        ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: hidden,
            waveform_visibility: &Default::default(),
            signals: None,
        },
        |_| None,
    )
}

/// The trials of two cards of one analysis are two families, each on a strip
/// of its own that its tag names.
#[test]
fn two_cards_of_one_analysis_draw_their_trials_as_two_families() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (id, card, index) in [(1, 1, 0), (2, 2, 0), (3, 1, 1), (4, 2, 1)] {
        let mut solved = trial(id, index, vec![0.0, 1.0], vec![0.0, 1.0]);
        solved.label = format!("Transient {card} · trial {}", index + 1);
        run.analyses.push(solved);
    }
    let built = models(&run, &HiddenFamilyTraces::default());
    let heads: Vec<_> = built
        .iter()
        .map(|strip| (strip.kind_tag.as_str(), strip.subtitle.as_str()))
        .collect();
    assert_eq!(
        heads,
        [
            ("TR 1", "Transient 1 · 2 trials"),
            ("TR 2", "Transient 2 · 2 trials"),
        ]
    );
}

#[test]
fn a_monte_carlo_transient_draws_its_trials_as_one_family_on_one_strip() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    // Retained out of trial order, on different grids, as members finish.
    run.analyses
        .push(trial(1, 1, vec![0.0, 0.5, 1.0], vec![0.0, 0.6, 1.1]));
    run.analyses
        .push(trial(2, 0, vec![0.0, 1.0], vec![0.0, 1.0]));
    run.analyses
        .push(trial(3, 2, vec![0.0, 0.25, 1.0], vec![0.0, 0.2, 0.9]));
    let built = models(&run, &HiddenFamilyTraces::default());

    let [strip] = built.as_slice() else {
        panic!("one strip for the family, got {}", built.len());
    };
    assert_eq!(strip.analysis_index, 1, "hosted by the first trial");
    assert_eq!(strip.subtitle, "Transient · 3 trials");
    let names: Vec<_> = strip
        .traces
        .iter()
        .map(|trace| trace.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["V(out) · trial 1", "V(out) · trial 2", "V(out) · trial 3"]
    );
    for (ordinal, (trace, analysis)) in strip.traces.iter().zip([1, 0, 2]).enumerate() {
        assert_eq!(trace.family_group_ordinal, Some(ordinal));
        assert!(trace.visible && !trace.overlay);
        // Each curve is the member's own retained samples, never a copy.
        let source = &run.analyses[analysis].waveforms[0];
        assert!(
            SharedWaveformValues::ptr_eq(&trace.x, &source.x)
                && SharedWaveformValues::ptr_eq(&trace.y, &source.y)
        );
    }
    let keys: HashSet<_> = strip
        .traces
        .iter()
        .map(|trace| trace.presentation_key)
        .collect();
    assert_eq!(keys.len(), 3, "every trial is its own family group");

    // The strip's per-member control hides one trial and only that one.
    let mut hidden = HiddenFamilyTraces::default();
    hidden.toggle(strip.traces[1].family_visibility_key.unwrap());
    let built = models(&run, &hidden);
    let visible: Vec<_> = built[0].traces.iter().map(|trace| trace.visible).collect();
    assert_eq!(visible, [true, false, true]);
}

/// A point opened from another page leaves its own curve of every signal and
/// hides the others; opening another point swaps them. An analysis drawn on
/// its own hides nothing.
#[test]
fn a_member_shown_alone_hides_every_other_curve_of_its_family() {
    let instances = [
        AnalysisInstanceId::new(),
        AnalysisInstanceId::new(),
        AnalysisInstanceId::new(),
    ];
    let run = stepped_divider(1, 1.0, &instances);
    let mut hidden = HiddenFamilyTraces::default();
    for (opened, drawn) in [(1, [false, true, false]), (0, [true, false, false])] {
        assert!(show_member_alone(&run, opened, &mut hidden));
        let built = models(&run, &hidden);
        let visible: Vec<_> = built[0].traces.iter().map(|trace| trace.visible).collect();
        assert_eq!(visible, drawn, "opened at {opened}");
    }

    let mut lone = SimulationRun::new(2, 0.0, ExecutionTarget::LocalDesktop);
    lone.analyses
        .push(trial(1, 0, vec![0.0, 1.0], vec![0.0, 1.0]));
    hidden.clear();
    assert!(!show_member_alone(&lone, 0, &mut hidden));
    assert!(hidden.is_empty());
}

/// Showing one member of a large family alone is one entry, not a key for
/// every curve of every other member; a curve of another member shown again
/// by hand is one more, and hidden again none.
#[test]
fn one_member_of_a_large_family_shown_alone_is_one_entry() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for index in 0..2_000 {
        let mut member = trial(index as u64 + 1, index, vec![0.0, 1.0], vec![0.0, 1.0]);
        member.waveforms = (0..50)
            .map(|signal| {
                RetainedTrace::new(format!("V(n{signal})"), vec![0.0, 1.0], vec![0.0, 1.0], "")
            })
            .collect();
        run.analyses.push(member);
    }
    let mut hidden = HiddenFamilyTraces::default();
    assert!(show_member_alone(&run, 7, &mut hidden));
    assert_eq!(hidden.entries(), 1);

    let host = AnalysisPresentationKey::new(run.dataset_id, &run.analyses[0]);
    let curve = |index: usize, signal: &str| {
        let member = run.analyses[index].family_member().expect("a trial");
        FamilyTraceVisibilityKey::new(host, member_key(member), signal, TraceKind::Value)
    };
    assert!(!hidden.contains(&curve(7, "V(n0)")) && !hidden.contains(&curve(7, "V(n49)")));
    assert!(hidden.contains(&curve(8, "V(n0)")) && hidden.contains(&curve(1_999, "V(n49)")));

    hidden.toggle(curve(8, "V(n0)"));
    assert!(!hidden.contains(&curve(8, "V(n0)")) && hidden.contains(&curve(8, "V(n1)")));
    assert_eq!(hidden.entries(), 2);
    hidden.toggle(curve(8, "V(n0)"));
    hidden.toggle(curve(7, "V(n0)"));
    assert!(hidden.contains(&curve(8, "V(n0)")) && hidden.contains(&curve(7, "V(n0)")));
    assert_eq!(hidden.entries(), 2);
}

#[test]
fn a_transient_that_names_no_member_keeps_its_own_strip() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    run.analyses
        .push(trial(1, 0, vec![0.0, 1.0], vec![0.0, 1.0]));
    run.analyses.push(
        AnalysisResult::new(2, AnalysisType::Transient, "Transient", 0.0).with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![1.0, 2.0], ""),
        ]),
    );
    let built = models(&run, &HiddenFamilyTraces::default());
    assert_eq!(built.len(), 2);
    assert_eq!(built[1].traces[0].family_group_ordinal, None);
    assert_eq!(built[0].subtitle, "Transient · 1 trial");
}

/// One `.STEP` point's analysis of `kind`, naming `c` at its point.
fn point(
    id: u64,
    kind: AnalysisType,
    index: usize,
    c: f64,
    waveforms: Vec<RetainedTrace>,
) -> AnalysisResult<RetainedTrace> {
    use rspice_results::provenance::AnalysisResultStepCoordinate;
    let member = AnalysisResultFamilyMember::StepPoint {
        index,
        coordinate: vec![AnalysisResultStepCoordinate {
            name: "c".to_owned(),
            value: c,
            unit: String::new(),
        }],
    };
    let provenance = AnalysisResultProvenance::new(
        AnalysisInstanceId::new(),
        ObjectRevision::INITIAL,
        ContentDigest::from_bytes([7; 32]),
        Vec::new(),
    )
    .unwrap()
    .with_family_member(Some(member.clone()))
    .unwrap();
    AnalysisResult::new(id, kind, format!("Sweep · {}", member.label()), 0.0)
        .with_waveforms(waveforms)
        .with_provenance(provenance)
}

#[test]
fn a_stepped_dc_sweep_draws_its_points_as_one_family_on_one_strip() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (index, scale) in [1.0, 2.0, 3.0].into_iter().enumerate() {
        run.analyses.push(point(
            index as u64 + 1,
            AnalysisType::DcSweep,
            index,
            scale,
            vec![RetainedTrace::new(
                "I(VD)",
                vec![0.0, 1.0, 2.0],
                vec![0.0, scale, scale],
                "A",
            )],
        ));
    }
    let built = models(&run, &HiddenFamilyTraces::default());
    let [strip] = built.as_slice() else {
        panic!("one strip for the family, got {}", built.len());
    };
    assert_eq!(strip.subtitle, "Sweep · 3 points");
    let names: Vec<_> = strip
        .traces
        .iter()
        .map(|trace| trace.name.as_str())
        .collect();
    assert_eq!(names, ["I(VD) · c=1", "I(VD) · c=2", "I(VD) · c=3"]);
    for (index, trace) in strip.traces.iter().enumerate() {
        assert_eq!(trace.family_group_ordinal, Some(index));
        assert!(SharedWaveformValues::ptr_eq(
            &trace.y,
            &run.analyses[index].waveforms[0].y
        ));
    }
}

/// Three steps of three voltages are nine colours, each signal's its own and
/// each step a shade of it; with one signal on the strip each step has a hue
/// of the theme, whatever parts of the signal are drawn.
#[test]
fn several_signals_of_a_sweep_keep_their_own_colours() {
    let stepped = |signals: &[&str]| {
        let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
        for index in 0..3 {
            let step = (index + 1) as f64;
            let wave = |name: &&str| {
                RetainedTrace::new(*name, vec![0.0, 1.0], vec![0.0, step], "").with_unit("V")
            };
            run.analyses.push(point(
                index as u64 + 1,
                AnalysisType::DcSweep,
                index,
                step,
                signals.iter().map(wave).collect(),
            ));
        }
        run
    };
    let drawn = |signals: &[&str], tokens: &Tokens| {
        let run = stepped(signals);
        let hidden = HiddenFamilyTraces::default();
        let mut built = models_in(&run, &hidden, tokens);
        crate::waves::cache::apply_waveform_visibility(
            &mut built,
            Some(&run),
            &Default::default(),
            &Default::default(),
            &hidden,
            &tokens.color.traces,
        );
        crate::waves::family_ink::ink_families(&mut built, tokens.color.canvas_bg);
        built.remove(0)
    };
    for color in [
        rspice_ui_kit::palette::INSTRUMENT_DARK,
        rspice_ui_kit::palette::INSTRUMENT_LIGHT,
    ] {
        let tokens = Tokens {
            color,
            ..Tokens::default()
        };
        let hues = &tokens.color.traces;
        let strip = drawn(&["V(in)", "V(out)", "V(sq)"], &tokens);
        let inks: HashSet<_> = strip.traces.iter().map(|trace| trace.color).collect();
        assert_eq!((strip.traces.len(), inks.len()), (9, 9));
        let signals: HashSet<_> = strip.traces.iter().map(|t| t.signal_color).collect();
        assert_eq!(signals, HashSet::from([hues[0], hues[1], hues[2]]));

        let strip = drawn(&["|V(out)|", "phase(V(out))"], &tokens);
        for trace in &strip.traces {
            let step = trace.family_group_ordinal.expect("a step");
            assert_eq!(trace.color, hues[step], "{}", trace.name);
        }
    }
}

#[test]
fn a_stepped_ac_sweep_draws_each_points_decibels_and_phase() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (index, (c, corner_magnitude)) in [(1e-9, 0.1), (1e-8, 0.01)].into_iter().enumerate() {
        run.analyses.push(point(
            index as u64 + 1,
            AnalysisType::Ac,
            index,
            c,
            vec![
                RetainedTrace::new("|V(out)|", vec![1.0, 1e3], vec![1.0, corner_magnitude], ""),
                RetainedTrace::new(
                    "phase(V(out))",
                    vec![1.0, 1e3],
                    vec![0.0, -45.0 * (index + 1) as f64],
                    "°",
                ),
            ],
        ));
    }
    // A member of another analysis kind is not a member of this family.
    run.analyses.push(point(
        3,
        AnalysisType::DcSweep,
        0,
        1.0,
        vec![RetainedTrace::new(
            "V(out)",
            vec![0.0, 1.0],
            vec![0.0, 1.0],
            "V",
        )],
    ));
    let built = models(&run, &HiddenFamilyTraces::default());
    assert_eq!(built.len(), 2, "the AC family and the DC point");
    let decibels: Vec<_> = built[0]
        .traces
        .iter()
        .filter(|trace| trace.kind == TraceKind::MagnitudeDb)
        .map(|trace| (trace.name.as_str(), trace.y.in_memory().unwrap()[1]))
        .collect();
    assert_eq!(
        decibels,
        [("|V(out)| · c=1n", -20.0), ("|V(out)| · c=10n", -40.0)]
    );
    let phases: Vec<_> = built[0]
        .traces
        .iter()
        .filter(|trace| trace.kind == TraceKind::PhaseDeg)
        .map(|trace| trace.y.in_memory().unwrap()[1])
        .collect();
    assert_eq!(phases, [-45.0, -90.0]);
}

/// One run of an imported LTspice `stepped` rawfile: no prepared task, the
/// run the file states on its import source.
fn imported_run(index: usize, member: AnalysisResultFamilyMember) -> AnalysisResult<RetainedTrace> {
    use rspice_results::result_import::{ResultImportFormat, ResultImportSource};
    let mut analysis = AnalysisResult::new(
        index as u64 + 1,
        AnalysisType::Transient,
        member.titled("Imported · Transient Analysis"),
        0.0,
    )
    .with_waveforms(vec![RetainedTrace::new(
        "V(out)",
        vec![0.0, 1.0],
        vec![0.0, 1.0 / (index + 1) as f64],
        "",
    )]);
    analysis.import_source = Some(ResultImportSource {
        source_name: "rc_step.raw".to_owned(),
        format: ResultImportFormat::SpiceRaw,
        coordinate: None,
        family_member: Some(member),
        event_dump: None,
    });
    analysis
}

#[test]
fn the_runs_of_an_imported_stepped_rawfile_draw_as_one_family() {
    use rspice_results::provenance::AnalysisResultStepCoordinate;
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (index, r) in [1000.0, 2000.0, 4000.0].into_iter().enumerate() {
        let member = AnalysisResultFamilyMember::StepPoint {
            index,
            coordinate: vec![AnalysisResultStepCoordinate {
                name: "r".to_owned(),
                value: r,
                unit: String::new(),
            }],
        };
        run.analyses.push(imported_run(index, member));
    }
    let built = models(&run, &HiddenFamilyTraces::default());
    let [strip] = built.as_slice() else {
        panic!("one strip for the runs, got {}", built.len());
    };
    assert_eq!(strip.subtitle, "Imported · Transient Analysis · 3 points");
    let names: Vec<_> = strip
        .traces
        .iter()
        .map(|trace| trace.name.as_str())
        .collect();
    assert_eq!(names, ["V(out) · r=1k", "V(out) · r=2k", "V(out) · r=4k"]);
}

#[test]
fn runs_no_log_names_are_numbered_from_one_as_their_points() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for index in 0..2 {
        let member = AnalysisResultFamilyMember::StepPoint {
            index,
            coordinate: Vec::new(),
        };
        run.analyses.push(imported_run(index, member));
    }
    assert_eq!(
        run.analyses[0].label,
        "Imported · Transient Analysis · point 1"
    );
    let built = models(&run, &HiddenFamilyTraces::default());
    let [strip] = built.as_slice() else {
        panic!("one strip for the runs, got {}", built.len());
    };
    let names: Vec<_> = strip
        .traces
        .iter()
        .map(|trace| trace.name.as_str())
        .collect();
    assert_eq!(names, ["V(out) · point 1", "V(out) · point 2"]);
}

/// A stepped family's members are told apart on the strip as ADS sequences
/// a swept dataset: each value of the swept quantity its own colour, and
/// the legend names each by its point. A trial keeps its signal's hue.
/// A family's members take their colours from the theme's trace hues, in
/// order, the one palette every curve is coloured from: no member draws in
/// a hue of its own, in any theme, however many members there are.
#[test]
fn every_member_draws_in_a_hue_of_the_themes_trace_palette() {
    use rspice_ui_kit::tokens::{Density, Direction, Mode};
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    // More stepped values than the palette has hues, then a population.
    for index in 0..9 {
        run.analyses.push(point(
            index as u64 + 1,
            AnalysisType::Ac,
            index,
            (index + 1) as f64 * 1e-9,
            vec![
                RetainedTrace::new("|V(out)|", vec![1.0, 1e3], vec![1.0, 0.5], ""),
                RetainedTrace::new("phase(V(out))", vec![1.0, 1e3], vec![0.0, -45.0], "°"),
            ],
        ));
    }
    for index in 0..4 {
        run.analyses.push(trial(
            index as u64 + 20,
            index,
            vec![0.0, 1.0],
            vec![0.0, index as f64],
        ));
    }
    for mode in [Mode::Dark, Mode::Light, Mode::HighContrast] {
        let tokens = Tokens::new(Direction::default(), mode, Density::default());
        let built = models_in(&run, &HiddenFamilyTraces::default(), &tokens);
        let members: Vec<_> = built
            .iter()
            .flat_map(|strip| &strip.traces)
            .filter(|trace| trace.family_group_ordinal.is_some())
            .collect();
        assert_eq!(members.len(), 9 * 2 + 4, "every member drawn in {mode:?}");
        for trace in members {
            assert!(
                tokens.color.traces.contains(&trace.color),
                "{} draws in {:?}, outside the {mode:?} trace palette",
                trace.name,
                trace.color
            );
        }
    }
}

#[test]
fn each_stepped_value_draws_in_its_own_colour() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (index, c) in [1e-9, 1e-8, 1e-7].into_iter().enumerate() {
        run.analyses.push(point(
            index as u64 + 1,
            AnalysisType::Transient,
            index,
            c,
            vec![RetainedTrace::new(
                "V(out)",
                vec![0.0, 1.0],
                vec![0.0, 1.0],
                "",
            )],
        ));
    }
    let built = models(&run, &HiddenFamilyTraces::default());
    let colours: HashSet<_> = built[0]
        .traces
        .iter()
        .map(|trace| trace.color.to_array())
        .collect();
    assert_eq!(colours.len(), 3, "one colour per stepped value");
    let names: Vec<_> = built[0]
        .traces
        .iter()
        .map(|trace| trace.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["V(out) · c=1n", "V(out) · c=10n", "V(out) · c=100n"]
    );

    let mut trials = SimulationRun::new(2, 0.0, ExecutionTarget::LocalDesktop);
    for index in 0..3 {
        trials.analyses.push(trial(
            index as u64 + 1,
            index,
            vec![0.0, 1.0],
            vec![0.0, 1.0],
        ));
    }
    let built = models(&trials, &HiddenFamilyTraces::default());
    let colours: HashSet<_> = built[0]
        .traces
        .iter()
        .map(|trace| trace.color.to_array())
        .collect();
    assert_eq!(colours.len(), 1, "a population keeps its signal's hue");
}

/// Two swept quantities: the first picks the colour, the second the dash.
#[test]
fn a_second_stepped_quantity_picks_the_dash() {
    use rspice_results::provenance::AnalysisResultStepCoordinate;
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (index, (r, c)) in [(1e3, 1e-9), (2e3, 1e-9), (1e3, 1e-8), (2e3, 1e-8)]
        .into_iter()
        .enumerate()
    {
        let member = AnalysisResultFamilyMember::StepPoint {
            index,
            coordinate: vec![
                AnalysisResultStepCoordinate {
                    name: "r".to_owned(),
                    value: r,
                    unit: String::new(),
                },
                AnalysisResultStepCoordinate {
                    name: "c".to_owned(),
                    value: c,
                    unit: String::new(),
                },
            ],
        };
        let provenance = AnalysisResultProvenance::new(
            AnalysisInstanceId::new(),
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([7; 32]),
            Vec::new(),
        )
        .unwrap()
        .with_family_member(Some(member.clone()))
        .unwrap();
        run.analyses.push(
            AnalysisResult::new(
                index as u64 + 1,
                AnalysisType::Transient,
                member.titled("Transient"),
                0.0,
            )
            .with_waveforms(vec![RetainedTrace::new(
                "V(out)",
                vec![0.0, 1.0],
                vec![0.0, 1.0],
                "",
            )])
            .with_provenance(provenance),
        );
    }
    let built = models(&run, &HiddenFamilyTraces::default());
    let styles: Vec<_> = built[0]
        .traces
        .iter()
        .map(|trace| {
            let style = trace.family_style.unwrap();
            (style.color.map(|color| color.ordinal), style.dash_ordinal)
        })
        .collect();
    assert_eq!(
        styles,
        [
            (Some(0), Some(0)),
            (Some(1), Some(0)),
            (Some(0), Some(1)),
            (Some(1), Some(1))
        ]
    );
}

/// One authored AC analysis solved at five PVT corners draws as one family
/// of five named curves on one frequency strip.
#[test]
fn a_five_corner_ac_run_draws_five_named_curves_on_one_strip() {
    use rspice_results::provenance::{AnalysisResultPvtPoint, AnalysisResultSourceDomain};
    let authored = AnalysisInstanceId::new();
    let corners = [
        ("tt", 27.0, 1.0),
        ("ff", -40.0, 1.2),
        ("ss", 125.0, 0.8),
        ("fs", 27.0, 1.1),
        ("sf", 27.0, 0.9),
    ];
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (index, (process, temperature, gain)) in corners.into_iter().enumerate() {
        let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
            AnalysisResultSourceDomain::SimulationPlan,
            AnalysisInstanceId::new(),
            authored,
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([7; 32]),
            Vec::new(),
        )
        .unwrap()
        .with_pvt_point(Some(
            AnalysisResultPvtPoint::new(process, None, temperature, None, index == 0).unwrap(),
        ));
        run.analyses.push(
            AnalysisResult::new(index as u64 + 1, AnalysisType::Ac, "AC", 0.0)
                .with_waveforms(vec![RetainedTrace::new(
                    "|V(out)|",
                    vec![1.0, 1e3],
                    vec![gain, gain / 10.0],
                    "",
                )])
                .with_provenance(provenance),
        );
    }
    let built = models(&run, &HiddenFamilyTraces::default());
    let [strip] = built.as_slice() else {
        panic!("one strip for the corners, got {}", built.len());
    };
    assert_eq!(strip.subtitle, "AC · 5 corners");
    let decibels: Vec<_> = strip
        .traces
        .iter()
        .filter(|trace| trace.kind == TraceKind::MagnitudeDb)
        .map(|trace| {
            (
                trace.name.clone(),
                format!("{:.2}", trace.y.in_memory().unwrap()[0]),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = [
        ("tt, temp=27 °C", 1.0_f64),
        ("ff, temp=\u{2212}40 °C", 1.2),
        ("ss, temp=125 °C", 0.8),
        ("fs, temp=27 °C", 1.1),
        ("sf, temp=27 °C", 0.9),
    ]
    .into_iter()
    .map(|(corner, gain)| {
        (
            format!("|V(out)| · {corner}"),
            format!("{:.2}", 20.0 * gain.log10()),
        )
    })
    .collect();
    assert_eq!(decibels, expected);
    let colours: HashSet<_> = strip
        .traces
        .iter()
        .filter(|trace| trace.kind == TraceKind::MagnitudeDb)
        .map(|trace| trace.color.to_array())
        .collect();
    assert_eq!(colours.len(), 5, "each corner its own colour");
}

/// One run of a divider whose upper leg steps through 1k, 2k and 4k over a
/// 1 kΩ lower leg, driven at `supply`: each point's `V(out)` is
/// `supply · 1k / (r + 1k)`. Each point is solved as the task `instances`
/// names, as every run of one plan solves it.
fn stepped_divider(
    id: u64,
    supply: f64,
    instances: &[AnalysisInstanceId],
) -> SimulationRun<AnalysisResult<RetainedTrace>> {
    use rspice_results::provenance::AnalysisResultStepCoordinate;
    let mut run = SimulationRun::new(id, 0.0, ExecutionTarget::LocalDesktop);
    for (index, (r, instance)) in [1e3, 2e3, 4e3].into_iter().zip(instances).enumerate() {
        let member = AnalysisResultFamilyMember::StepPoint {
            index,
            coordinate: vec![AnalysisResultStepCoordinate {
                name: "r".to_owned(),
                value: r,
                unit: String::new(),
            }],
        };
        let provenance = AnalysisResultProvenance::new(
            *instance,
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([7; 32]),
            Vec::new(),
        )
        .unwrap()
        .with_family_member(Some(member.clone()))
        .unwrap();
        let out = supply * 1e3 / (r + 1e3);
        run.analyses.push(
            AnalysisResult::new(
                index as u64 + 1,
                AnalysisType::Transient,
                format!("Transient · {}", member.label()),
                0.0,
            )
            .with_waveforms(vec![
                RetainedTrace::new("V(out)", vec![0.0, 1e-5], vec![out, out], "").with_unit("V"),
            ])
            .with_provenance(provenance),
        );
    }
    run
}

/// A stepped run overlaid on another of the same plan is compared member for
/// member, as ViVA and ADS overlay every subtrace of a swept dataset: each
/// stepped value's curve of the overlaid run reads that run's own solve of
/// the value, in the value's colour and under its name.
#[test]
fn a_stepped_run_overlays_every_member_on_its_own_counterpart() {
    let instances = [
        AnalysisInstanceId::new(),
        AnalysisInstanceId::new(),
        AnalysisInstanceId::new(),
    ];
    let shown = stepped_divider(1, 1.0, &instances);
    let earlier = stepped_divider(2, 2.0, &instances);
    let built = build_models(
        &[&shown, &earlier],
        &mut DerivedSeries::default(),
        &Tokens::default(),
        ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: &Default::default(),
            waveform_visibility: &Default::default(),
            signals: None,
        },
        |_| None,
    );
    let [strip] = built.as_slice() else {
        panic!("one strip for the family, got {}", built.len());
    };
    assert_eq!(strip.subtitle, "Transient · 3 points · +1 run overlaid");
    let read = |overlay: bool| -> Vec<(String, f64, [u8; 4])> {
        strip
            .traces
            .iter()
            .filter(|trace| trace.overlay == overlay)
            .map(|trace| {
                (
                    trace.name.clone(),
                    trace.y.in_memory().unwrap()[0],
                    trace.color.to_array(),
                )
            })
            .collect()
    };
    let (own, overlaid) = (read(false), read(true));
    let expected = |supply: f64| -> Vec<(String, f64)> {
        [("1k", 1e3), ("2k", 2e3), ("4k", 4e3)]
            .into_iter()
            .map(|(spelled, r)| (format!("V(out) · r={spelled}"), supply * 1e3 / (r + 1e3)))
            .collect()
    };
    let named = |traces: &[(String, f64, [u8; 4])]| -> Vec<(String, f64)> {
        traces
            .iter()
            .map(|(name, value, _)| (name.clone(), *value))
            .collect()
    };
    assert_eq!(named(&own), expected(1.0));
    assert_eq!(
        named(&overlaid),
        expected(2.0),
        "every member of the overlaid run, each from its own solve"
    );
    for (own, overlaid) in own.iter().zip(&overlaid) {
        assert_eq!(own.2, overlaid.2, "{}: the member's colour", own.0);
    }
    assert!(
        strip
            .traces
            .iter()
            .filter(|trace| trace.overlay)
            .all(|trace| trace.run_id == 2)
    );
}

#[test]
fn a_family_is_named_by_its_quantity_and_each_members_value() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    for (index, c) in [1e-9, 2e-9, 5e-9].into_iter().enumerate() {
        run.analyses.push(point(
            index as u64 + 1,
            AnalysisType::Ac,
            index,
            c,
            vec![RetainedTrace::new(
                "|V(out)|",
                vec![1.0, 1e3],
                vec![1.0, 0.5],
                "",
            )],
        ));
    }
    let family = family_of(&run.analyses, 1).expect("the second point is a member");
    assert_eq!(family.span().as_deref(), Some("c = 1n \u{2026} 5n"));
    assert_eq!(
        family.pane_name(&run.analyses[0].label),
        "Sweep · c = 1n \u{2026} 5n (3\u{a0}points)"
    );
    assert_eq!(
        family.by_value(),
        (
            Some("c".to_owned()),
            vec!["1n".to_owned(), "2n".to_owned(), "5n".to_owned()]
        )
    );
    // Each member's own title names it as the legend does.
    assert_eq!(member_title(&run.analyses[1]), "Sweep · c = 2n");
}

/// One AC analysis of the authored `authored`, solved at `point`.
fn run_set_point(
    id: u64,
    authored: AnalysisInstanceId,
    point: rspice_results::provenance::AnalysisResultPvtPoint,
) -> AnalysisResult<RetainedTrace> {
    let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
        rspice_results::provenance::AnalysisResultSourceDomain::SimulationPlan,
        AnalysisInstanceId::new(),
        authored,
        ObjectRevision::INITIAL,
        ContentDigest::from_bytes([7; 32]),
        Vec::new(),
    )
    .unwrap()
    .with_pvt_point(Some(point));
    AnalysisResult::new(id, AnalysisType::Ac, "AC", 0.0)
        .with_waveforms(vec![RetainedTrace::new(
            "|V(out)|",
            vec![1.0, 1e3],
            vec![1.0, 0.1],
            "",
        )])
        .with_provenance(provenance)
}

/// A run set's family is named by what its points are: a sweep over
/// temperature is points, not corners; named corners are corners, and so is
/// the nominal among them; a mix of corners and sweep points is points, the
/// word both answer to. A point nothing varying names is the nominal, and a
/// sweep over two quantities names each point by its values in both.
#[test]
fn a_run_set_family_is_counted_as_corners_only_when_its_points_are_corners() {
    use rspice_results::provenance::{
        AnalysisResultPvtPoint, AnalysisResultSweptAxis, AnalysisResultSweptValue,
    };
    let at = |temperature: f64, nominal: bool, corner: Option<&str>| {
        AnalysisResultPvtPoint::new("tt", None, temperature, None, nominal)
            .unwrap()
            .with_corner(corner.map(str::to_owned))
            .unwrap()
    };
    let family = |points: Vec<AnalysisResultPvtPoint>| {
        let authored = AnalysisInstanceId::new();
        let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
        for (index, point) in points.into_iter().enumerate() {
            run.analyses
                .push(run_set_point(index as u64 + 1, authored, point));
        }
        family_of(&run.analyses, 0).expect("the points draw as one family")
    };
    let labels = |family: &FamilyMembers| {
        family
            .members
            .iter()
            .map(|(_, label)| label.clone())
            .collect::<Vec<_>>()
    };
    let sweep = family(vec![
        at(-40.0, false, None),
        at(27.0, true, None),
        at(125.0, false, None),
    ]);
    assert_eq!(
        sweep.pane_name("AC"),
        "AC \u{b7} temp = \u{2212}40 \u{2026} 125 (3\u{a0}points)"
    );
    let corners = family(vec![
        at(27.0, true, None),
        at(27.0, false, Some("slow")),
        at(27.0, false, Some("fast")),
    ]);
    assert_eq!(corners.pane_name("AC"), "AC (3\u{a0}corners)");
    assert_eq!(labels(&corners), ["Nominal", "slow", "fast"]);
    assert_eq!(corners.noun(), "Corner");
    let mix = family(vec![
        at(27.0, true, None),
        at(-40.0, false, Some("cold")),
        at(85.0, false, None),
        at(125.0, false, None),
    ]);
    assert_eq!(mix.pane_name("AC"), "AC (4\u{a0}points)");
    let loaded = |temperature: f64, rload: &str| {
        at(temperature, false, None)
            .with_swept_values(vec![AnalysisResultSweptValue {
                axis: AnalysisResultSweptAxis::Parameter,
                name: "rload".to_owned(),
                value: rload.to_owned(),
            }])
            .unwrap()
    };
    let grid = family(vec![
        loaded(-40.0, "1k"),
        loaded(-40.0, "10k"),
        loaded(125.0, "1k"),
    ]);
    assert_eq!(grid.pane_name("AC"), "AC (3\u{a0}points)");
    assert_eq!(grid.noun(), "Point");
    assert_eq!(
        labels(&grid),
        [
            "temp=\u{2212}40 °C, rload=1k",
            "temp=\u{2212}40 °C, rload=10k",
            "temp=125 °C, rload=1k"
        ]
    );
    assert_eq!(
        grid.by_value(),
        (
            Some("temp, rload".to_owned()),
            vec![
                "\u{2212}40, 1k".to_owned(),
                "\u{2212}40, 10k".to_owned(),
                "125, 1k".to_owned()
            ]
        )
    );
}

/// Corners & sweeps' Monte Carlo run is counted in trials: each trial is
/// named by its number, and the nominal point the run solves first, which
/// is no trial, is named as the nominal and counted beside them, in the
/// pane's name, the strip's subtitle and the legend's entry for a signal
/// that is the same at every member. The run set names each trial's point
/// as its corner ("Trial 3"); the trial it drew is what makes it a trial.
#[test]
fn a_monte_carlo_runs_family_is_counted_in_trials_beside_its_nominal() {
    use rspice_results::provenance::{AnalysisResultPvtPoint, AnalysisResultTrial};
    let run_of = |nominal_first: bool, trials: u64| {
        let authored = AnalysisInstanceId::new();
        let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
        let numbers = nominal_first
            .then_some(None)
            .into_iter()
            .chain((1..=trials).map(Some));
        for (index, trial) in numbers.enumerate() {
            let point = AnalysisResultPvtPoint::new("tt", Some(1.8), 27.0, None, trial.is_none())
                .unwrap()
                .with_corner(trial.map(|number| format!("Trial {number}")))
                .unwrap()
                .with_trial(trial.map(|number| AnalysisResultTrial {
                    number,
                    seed: 12345,
                }));
            run.analyses
                .push(run_set_point(index as u64 + 1, authored, point));
        }
        run
    };
    let labels = |family: &FamilyMembers| {
        family
            .members
            .iter()
            .map(|(_, label)| label.clone())
            .collect::<Vec<_>>()
    };
    let run = run_of(true, 12);
    let with_nominal = family_of(&run.analyses, 0).expect("the trials draw as one family");
    assert_eq!(
        with_nominal.pane_name("AC"),
        "AC (nominal and 12\u{a0}trials)"
    );
    assert_eq!(with_nominal.count(), "nominal and 12 trials");
    assert_eq!(with_nominal.noun(), "Trial");
    assert_eq!(with_nominal.plural(), "trials");
    let mut expected = vec!["Nominal".to_owned()];
    expected.extend((1..=12).map(|number| format!("trial {number}")));
    assert_eq!(labels(&with_nominal), expected);
    assert_eq!(with_nominal.by_value().0, None);

    // Every member's response is the same curve, so the legend names the
    // signal once for all of them, or for those of them a reader shows.
    let built = models(&run, &HiddenFamilyTraces::default());
    let [strip] = built.as_slice() else {
        panic!("one strip for the family, got {}", built.len());
    };
    assert_eq!(strip.subtitle, "AC \u{b7} nominal and 12 trials");
    let curve: Vec<usize> = strip
        .traces
        .iter()
        .enumerate()
        .filter(|(_, trace)| trace.name.starts_with("|V(out)| \u{b7} "))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        curve.len(),
        13,
        "{:?}",
        strip
            .traces
            .iter()
            .map(|trace| &trace.name)
            .collect::<Vec<_>>()
    );
    // The trials are one population in their signal's own hue, thinner and
    // fainter than the nominal's curve, which is stroked over them.
    for (place, &trace) in curve.iter().enumerate() {
        let trace = &strip.traces[trace];
        let style = trace.family_style.expect("a member's style");
        assert_eq!(style.color, None, "member {place}");
        assert_eq!(style.width_points, (place > 0).then_some(1.0));
        assert_eq!(trace.color == trace.signal_color, place == 0);
    }
    let stroked = crate::waves::pane::nominals_last(strip, &curve);
    assert_eq!(stroked.last(), curve.first());
    assert_eq!(stroked.len(), 13);
    // The legend row names the nominal, and the twelve trials once.
    let (named, trials) = crate::waves::header::trials_as_one(strip, &curve);
    assert_eq!(named, curve[..2]);
    assert_eq!(trials.len(), 1);
    assert_eq!(trials[&curve[1]], curve[1..]);
    assert_eq!(
        strip.family.as_ref().map(|family| family.count()),
        Some("nominal and 12 trials".to_owned())
    );
    let named = |members: &[usize]| {
        crate::waves::header::coincident_name(strip, members, &|name: &str| {
            std::borrow::Cow::Borrowed(name)
        })
    };
    for (members, words) in [
        (&curve[..], "same at the nominal and all 12 trials"),
        (&curve[..2], "same at the nominal and 1 trial"),
        (&curve[1..4], "same at 3 trials"),
    ] {
        let name = named(members);
        assert!(name.ends_with(&format!(" \u{b7} {words}")), "{name}");
    }

    let run = run_of(false, 3);
    let trials_alone = family_of(&run.analyses, 0).expect("the trials draw as one family");
    assert_eq!(trials_alone.pane_name("AC"), "AC (3\u{a0}trials)");
    assert_eq!(labels(&trials_alone), ["trial 1", "trial 2", "trial 3"]);
    // With no nominal to read them against, the trials keep their full ink.
    let built = models(&run, &HiddenFamilyTraces::default());
    assert!(
        built[0]
            .traces
            .iter()
            .all(|trace| trace.color == trace.signal_color)
    );
}

/// A list of a run's analyses keeps the nominal point's on their own and
/// folds the others by what their points are, each member once with every
/// analysis solved at it. A run solved at one point folds nothing.
#[test]
fn a_run_folds_into_its_nominal_analyses_and_its_families() {
    use rspice_results::provenance::{AnalysisResultPvtPoint, AnalysisResultTrial};
    let at = |celsius: f64, corner: Option<&str>, trial: Option<u64>| {
        let nominal = celsius == 27.0 && corner.is_none() && trial.is_none();
        AnalysisResultPvtPoint::new("tt", None, celsius, None, nominal)
            .unwrap()
            .with_corner(corner.map(str::to_owned))
            .unwrap()
            .with_trial(trial.map(|number| AnalysisResultTrial { number, seed: 7 }))
    };
    let told = |analyses: &[AnalysisResult<RetainedTrace>]| {
        let folds = folded_analyses(analyses);
        for (at, family) in folds.families.iter().enumerate() {
            for &analysis in family.members.iter().flatten() {
                assert_eq!(folds.family_of(analysis), Some(at));
            }
        }
        let families: Vec<_> = folds
            .families
            .iter()
            .map(|family| (family.title(), family.members.clone()))
            .collect();
        (folds.outside, families)
    };
    let solved = |points: &[AnalysisResultPvtPoint], analyses: usize| {
        let authored: Vec<_> = (0..analyses).map(|_| AnalysisInstanceId::new()).collect();
        let run: Vec<_> = points
            .iter()
            .flat_map(|point| authored.iter().map(move |&authored| (point, authored)))
            .enumerate()
            .map(|(id, (point, authored))| run_set_point(id as u64 + 1, authored, point.clone()))
            .collect();
        told(&run)
    };
    let nominal = at(27.0, None, None);
    assert_eq!(
        solved(
            &[
                nominal.clone(),
                at(27.0, None, Some(1)),
                at(27.0, None, Some(2))
            ],
            2
        ),
        (
            vec![0, 1],
            vec![(
                "Monte Carlo \u{b7} 2 trials".to_owned(),
                vec![vec![2, 3], vec![4, 5]]
            )]
        )
    );
    assert_eq!(
        solved(
            &[
                nominal.clone(),
                at(125.0, Some("hot"), None),
                at(-40.0, Some("cold"), None),
                at(27.0, None, Some(1)),
            ],
            1
        ),
        (
            vec![0],
            vec![
                ("Monte Carlo \u{b7} 1 trial".to_owned(), vec![vec![3]]),
                ("Corners \u{b7} 2".to_owned(), vec![vec![1], vec![2]]),
            ]
        )
    );
    assert_eq!(
        solved(&[at(-40.0, None, None), nominal, at(125.0, None, None)], 1),
        (
            vec![1],
            vec![("Sweep \u{b7} 2 points".to_owned(), vec![vec![0], vec![2]])]
        )
    );
    assert_eq!(
        solved(&[at(125.0, None, None)], 2),
        (vec![0, 1], Vec::new())
    );

    // A deck's own sweep has no nominal point, and lists in sweep order.
    let stepped = |index: usize, id| {
        point(
            id,
            AnalysisType::Ac,
            index,
            (index + 1) as f64 * 1e-9,
            Vec::new(),
        )
    };
    let run = [stepped(1, 1), stepped(0, 2)];
    assert_eq!(
        told(&run),
        (
            Vec::new(),
            vec![("Sweep \u{b7} 2 points".to_owned(), vec![vec![1], vec![0]])]
        )
    );
    assert_eq!(member_name(&run[0], |_| None).as_deref(), Some("c = 2n"));
}
