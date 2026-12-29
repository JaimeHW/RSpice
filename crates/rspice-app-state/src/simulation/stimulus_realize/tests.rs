//! What the bridge has to agree with: the deck, the parser, and the evaluator.

use super::*;
use rspice_core::netlist::ParamContext;
use rspice_design::properties::PropertyCatalog;

use crate::simulation::table_route::{fixture_source_data, project_source_data};
use crate::state::stimulus_library::definition::{StimulusFamily, StimulusKind, StoredDataFile};
use crate::state::stimulus_library::library::StimulusLibrary;
use crate::state::{Point, SchematicState, Wire};

/// A refused added tone is named as the editor's tone table names it, in a
/// sentence without the parser's line number: the parser counts the sine's
/// own tone as tone 1, so its tone 3 is the second tone added.
#[test]
fn a_refused_tone_is_named_as_the_editor_numbers_it() {
    let refusal = |card: &str| {
        plain_refusal(
            rspice_core::netlist::parse_source_spec_text(
                card,
                0,
                &rspice_core::netlist::ParamContext::new(),
            )
            .expect_err("a card the engine refuses"),
        )
    };
    assert_eq!(
        refusal("SIN(0 1 1k) TONE(1m 2k) TONE(1m 0)"),
        "Added tone 2's frequency must be positive, not 0."
    );
    assert!(
        !refusal("SIN(0 1 1k) TONE(1m 0)").contains("Syntax error"),
        "the parser's line number reached the reader"
    );
}

/// The samples of a trace the window can carry, or a failure naming the band
/// it produced instead.
fn curve_of(trace: &WaveformTrace) -> &[(f64, f64)] {
    match trace {
        WaveformTrace::Curve(samples) => samples,
        WaveformTrace::Envelope { cycles, .. } => {
            panic!("this window is a {cycles:?}-cycle band, not a curve")
        }
    }
}

fn timing(tstop: f64) -> PreviewTiming {
    PreviewTiming {
        tstep: tstop / 1000.0,
        tstop,
        from_analysis: true,
        ..PreviewTiming::default()
    }
}

/// A source seeded exactly as placement seeds one: nothing authored, so every
/// field resolves to the sheet's own default.
fn seeded(kind: ComponentType) -> Component {
    let mut component = Component::new(1, kind, Point::origin());
    component.name = format!("{}1", kind.spice_prefix());
    if kind.is_pwl_file_source() {
        component.value = "table.csv".to_owned();
    }
    component
}

#[test]
fn every_placeable_source_seeded_from_its_sheet_parses_as_the_engine_reads_it() {
    let registry = PropertyCatalog::new();
    for family in StimulusFamily::ALL {
        for kind in [StimulusKind::Voltage, StimulusKind::Current] {
            let component_type = family.component_type(kind);
            assert!(
                registry.get(component_type).is_some(),
                "{component_type:?} has no property sheet"
            );
            let component = seeded(component_type);
            let spec = source_spec(&component, fixture_source_data(), &PreviewVariables::none())
                .unwrap_or_else(|error| panic!("{component_type:?}: {error}"));
            assert!(
                !matches!(spec, SourceSpec::RfPort { .. }),
                "{component_type:?} is not a port"
            );
        }
    }
}

/// The card the bridge writes has to be the card the deck writes, or a preview
/// is showing a source the run will not have.
#[test]
fn the_bridge_writes_the_card_the_generated_deck_carries() {
    let mut schematic = SchematicState::default();
    let mut source = Component::new(1, ComponentType::VoltageSourcePulse, Point::new(4, 4));
    source.name = "V1".to_owned();
    source.value = "0".to_owned();
    source.params = "v2=5 tr=1n tf=1n pw=1u per=2u".to_owned();
    schematic
        .document_mut_for_test()
        .components
        .push(source.clone());

    let generator_card =
        source_card_text(&source, ["in", "0"], fixture_source_data()).expect("card");
    assert_eq!(generator_card, "V1 in 0 PULSE(0 5 0 1n 1n 1u 2u)");

    // The same instance inside a real deck emits the same specification; only
    // the nets differ, because the sheet resolves those and the bridge names
    // them.
    schematic
        .document_mut_for_test()
        .wires
        .push(Wire::new(1, vec![Point::new(4, 4), Point::new(8, 4)]));
    let deck =
        rspice_simulation::netlist_gen::NetlistGenerator::new(&schematic, fixture_source_data())
            .finish(&[], &[])
            .netlist;
    let deck_card = deck
        .lines()
        .find(|line| line.starts_with("V1 "))
        .expect("the deck emits V1");
    let specification = specification_of(deck_card).expect("a specification");
    assert_eq!(specification, "PULSE(0 5 0 1n 1n 1u 2u)");
}

/// A source that follows a stimulus writes the card a local source holding
/// the same drive writes: following is where the values come from, never a
/// second spelling of them.
#[test]
fn a_follower_writes_the_card_a_local_source_with_its_drive_writes() {
    let mut plain = Component::new(1, ComponentType::VoltageSourceSin, Point::origin());
    plain.name = "V1".to_owned();
    plain.params = "va=3m freq=1k".to_owned();

    let mut definition = crate::state::stimulus_library::definition::StimulusDefinition::new(
        "sensor_diff_1k",
        ComponentType::VoltageSourceSin,
    )
    .expect("definition");
    definition.params = "va=3m freq=1k".to_owned();
    let mut follower = plain.clone();
    definition.use_on(&mut follower).expect("use");
    let mut library = StimulusLibrary::default();
    library.insert(definition).expect("insert");

    assert!(follower.follows.is_some());
    assert_eq!(
        source_card_text(&follower, ["in", "0"], project_source_data(None, &library)),
        source_card_text(&plain, ["in", "0"], fixture_source_data())
    );
    // Without its stimulus the follower drives nothing, and says so.
    let refusal = source_card_text(&follower, ["in", "0"], fixture_source_data())
        .expect_err("a follower whose stimulus is gone is refused");
    assert!(
        refusal.iter().any(|error| error.contains("V1")),
        "{refusal:?}"
    );
}

#[test]
fn a_definition_realizes_through_a_source_that_follows_it() {
    let mut definition = crate::state::stimulus_library::definition::StimulusDefinition::new(
        "sensor_diff_1k",
        ComponentType::VoltageSourceSin,
    )
    .expect("definition");
    definition.value = "0".to_owned();
    definition.params = "va=3m freq=1k".to_owned();

    let card = crate::simulation::stimulus_realize::definition_card_text(&definition, ["p", "n"])
        .expect("card");
    assert_eq!(card, "sensor_diff_1k p n SIN(0 3m 1k 0 0 0)");

    let mut instance = Component::new(9, ComponentType::VoltageSourceSin, Point::origin());
    instance.name = "V9".to_owned();
    definition.use_on(&mut instance).expect("use");
    let mut library = StimulusLibrary::default();
    library.insert(definition).expect("insert");
    assert_eq!(
        source_card_text(&instance, ["p", "n"], project_source_data(None, &library)).expect("card"),
        "V9 p n SIN(0 3m 1k 0 0 0)"
    );
}

/// A source that follows a stimulus reading `{vdd}` holds none of its fields
/// itself, so what it reads is taken from its card: it is drawn at the active
/// test's value and lists it, and without one says which name is missing.
#[test]
fn a_follower_reads_its_stimulus_variables_at_the_test_value() {
    use rspice_simulation_contract::design_variable::DesignVariable;
    use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
    use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;

    let mut definition = crate::state::stimulus_library::definition::StimulusDefinition::new(
        "vdd_step",
        ComponentType::VoltageSourcePulse,
    )
    .expect("definition");
    definition.value = "0".to_owned();
    definition.params = "v2={vdd} tr=1u tf=1u pw=500u per=1m".to_owned();
    let mut follower = Component::new(3, ComponentType::VoltageSourcePulse, Point::origin());
    follower.name = "V3".to_owned();
    definition.use_on(&mut follower).expect("use");
    let mut library = StimulusLibrary::default();
    library.insert(definition).expect("insert");
    let variables = PreviewVariables::of(&EffectiveDesignVariables::own(&[DesignVariable::new(
        "VDD",
        "3.3",
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a variable")]));

    let read = read_source(&follower, project_source_data(None, &library), &variables)
        .expect("the follower reads");
    assert_eq!(
        read.used,
        vec![VariableUsed {
            name: "VDD".to_owned(),
            value: 3.3,
        }]
    );
    let SourceSpec::Pulse { v2, .. } = read.spec else {
        panic!("a pulse: {:?}", read.spec);
    };
    assert!((v2 - 3.3).abs() < 1e-12, "{v2}");

    let refusal = read_source(
        &follower,
        project_source_data(None, &library),
        &PreviewVariables::none(),
    )
    .expect_err("a test without vdd cannot read it");
    assert!(
        refusal.eq_ignore_ascii_case("vdd is not defined in the active test."),
        "{refusal}"
    );
}

#[test]
fn a_component_that_is_not_an_independent_source_is_not_realized() {
    assert!(!is_independent_source(ComponentType::Resistor));
    assert!(!is_independent_source(ComponentType::BehavioralSource));
    assert!(is_independent_source(ComponentType::CurrentSourcePwlFile));
}

/// `PULSE(V1 V2 TD TR TF 0)` with the period omitted resolves to PER = TSTOP:
/// one triangle of zero width, then V1 for the rest of the run. The old
/// hand-rolled sampler read the same card as a 50 % square wave.
///
/// The triangle is two nanoseconds wide in a millisecond window, so no grid a
/// plot can afford lands on it: sampled uniformly, this card drew a flat line
/// at V1 and the one event in the whole run was invisible. Merging the
/// waveform's own breakpoints is what puts it back.
///
/// The card is spelled here rather than emitted from a placed component,
/// because the netlist generator cannot write this form: `format_source_value`
/// substitutes its own `pw=1u per=2u` for an omitted width and period, so the
/// only way an RSpice project holds such a pulse is a deck someone wrote. The
/// bridge reads such a deck's source exactly as the engine does, which is what
/// this pins.
#[test]
fn a_zero_width_pulse_previews_as_one_triangle_then_v1() {
    let spec = rspice_core::netlist::parse_source_spec_text(
        "PULSE(0 5 0 1n 1n 0)",
        0,
        &ParamContext::new(),
    )
    .expect("spec");
    let timing = timing(1e-3);
    let peak = evaluate_at(&spec, 0.5e-9, timing);
    assert!(
        (peak - 2.5).abs() < 1e-9,
        "halfway up the rising edge is halfway to V2: {peak}"
    );

    let trace = sample_trace(&spec, timing.window(64), timing);
    let run = curve_of(&trace);
    assert!(
        run.iter()
            .any(|(time, value)| (time - 1e-9).abs() < 1e-16 && (value - 5.0).abs() < 1e-12),
        "the one event of the whole run is drawn at its own crest: {run:?}"
    );
    // Past the falling edge it is back at V1 for the whole stop time — the
    // period is TSTOP, so the triangle never comes round again.
    assert!(
        run.iter()
            .filter(|(time, _)| *time > 2e-9)
            .all(|(_, value)| value.abs() < 1e-12),
        "a zero-width pulse contributes nothing after its edges: {run:?}"
    );
    let readouts = trace.readouts().expect("readouts");
    assert!((readouts.span() - 5.0).abs() < 1e-12, "{readouts:?}");
}

/// `PULSE(V1 V2 TD TR TF)` with the width omitted previews as the plan's run
/// reads it. RSpice's own rules take QSPICE's default, the ngspice dialect the
/// ngspice manual's (§4.1.1) and the Xyce dialect Xyce's, and all three hold V2
/// to the stop (QSPICE and Xyce 7.10 measured). A project drawn in LTspice
/// takes LTspice's default, which runs the card as one zero-width triangle
/// (LTspice 26.1.1 measured).
#[test]
fn an_edges_only_pulse_previews_by_the_plans_rules() {
    use rspice_core::config::SpiceDialect;
    let spec =
        rspice_core::netlist::parse_source_spec_text("PULSE(0 5 0 1n 1n)", 0, &ParamContext::new())
            .expect("spec");
    let best = timing(1e-3);
    for rules in [
        SpiceDialect::BestAvailable.into(),
        SpiceDialect::Ngspice.into(),
        SpiceDialect::Xyce.into(),
    ] {
        let timing = PreviewTiming { rules, ..best };
        let held = evaluate_at(&spec, 0.5e-3, timing);
        assert!((held - 5.0).abs() < 1e-12, "{rules:?}: {held}");
    }
    let ltspice = PreviewTiming {
        rules: SourceRules::new(
            SpiceDialect::BestAvailable,
            Some(rspice_core::netlist::SourceSimulator::Ltspice),
        ),
        ..best
    };
    assert!((evaluate_at(&spec, 1e-9, ltspice) - 5.0).abs() < 1e-12);
    assert!(evaluate_at(&spec, 0.5e-3, ltspice).abs() < 1e-12);
}

/// The preview fills an omitted field with the default of the simulator the
/// plan follows, as the run does: an `SFFM` with no modulation index is a plain
/// carrier under RSpice's own rules (QSPICE's MDI 0) and modulated under the
/// ngspice dialect (the ngspice manual's MDI 90 and FS 5/TSTOP, here 5 kHz).
#[test]
fn the_preview_fills_omitted_fields_by_the_plans_rules() {
    let spec =
        rspice_core::netlist::parse_source_spec_text("SFFM(0 1 1meg)", 0, &ParamContext::new())
            .expect("spec");
    let best = timing(1e-3);
    let ngspice = PreviewTiming {
        rules: rspice_core::config::SpiceDialect::Ngspice.into(),
        ..best
    };
    // A quarter of a carrier cycle past 250 whole ones: the plain carrier is
    // at its crest.
    let time = 2.5025e-4;
    let plain = evaluate_at(&spec, time, best);
    assert!((plain - 1.0).abs() < 1e-9, "{plain}");
    let tau = std::f64::consts::TAU;
    let expected = (tau * 1e6 * time + 90.0 * (tau * 5e3 * time).sin()).sin();
    let modulated = evaluate_at(&spec, time, ngspice);
    assert!(
        (modulated - expected).abs() < 1e-9,
        "{modulated} vs {expected}"
    );
    assert!((modulated - plain).abs() > 0.1, "{modulated} vs {plain}");
}

/// A pulse that authors its width is the square wave it looks like, so the
/// rule above is a rule about omission and not about pulses.
#[test]
fn an_authored_pulse_width_still_previews_as_a_train() {
    let mut source = Component::new(1, ComponentType::VoltageSourcePulse, Point::origin());
    source.name = "V1".to_owned();
    source.value = "0".to_owned();
    source.params = "v2=5 tr=1n tf=1n pw=1u per=2u".to_owned();

    let spec =
        source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec");
    let readouts = sample_trace(
        &spec,
        PreviewWindow {
            start: 0.0,
            stop: 4e-6,
            samples: 401,
        },
        timing(1e-3),
    )
    .readouts()
    .expect("readouts");
    assert!((readouts.maximum - 5.0).abs() < 1e-9, "{readouts:?}");
    assert!(readouts.minimum.abs() < 1e-9, "{readouts:?}");
}

/// The SFFM pin. An authored `FC=0` is read as omitted and the engine puts
/// `1 / TSTOP` in its place, so the same card previews differently under two
/// stop times — which is exactly why the card names the transient it used.
#[test]
fn an_sffm_carrier_of_zero_previews_with_the_engine_tstop_substitution() {
    let mut source = Component::new(1, ComponentType::VoltageSourceSffm, Point::origin());
    source.name = "V1".to_owned();
    source.value = "0".to_owned();
    source.params = "va=1 fc=0 mdi=0 fm=1k".to_owned();

    let spec =
        source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec");
    let window = PreviewWindow {
        start: 0.0,
        stop: 1e-3,
        samples: 129,
    };
    let fast = sample_trace(&spec, window, timing(1e-3));
    let slow = sample_trace(&spec, window, timing(1e-1));

    assert_ne!(
        fast, slow,
        "an omitted carrier resolves against TSTOP, so the two runs cannot agree"
    );
    let fast_span = fast.readouts().expect("readouts").span();
    let slow_span = slow.readouts().expect("readouts").span();
    assert!(
        fast_span > slow_span,
        "1 / TSTOP is a faster carrier at the shorter stop time: {fast_span} vs {slow_span}"
    );
}

#[test]
fn a_file_backed_source_says_what_its_preview_is_missing() {
    let mut source = Component::new(1, ComponentType::VoltageSourcePwlFile, Point::origin());
    source.name = "V1".to_owned();
    source.value = "bridge_step.csv".to_owned();

    let spec =
        source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec");
    let defect = preview_defect(&spec).expect("a stated defect");
    assert!(defect.contains("bridge_step.csv"), "{defect}");

    let mut sine = Component::new(2, ComponentType::VoltageSourceSin, Point::origin());
    sine.name = "V2".to_owned();
    assert!(
        preview_defect(
            &source_spec(&sine, fixture_source_data(), &PreviewVariables::none()).expect("spec")
        )
        .is_none()
    );
}

/// The engine's spec evaluator returns exactly the DC level for TRNOISE: the
/// train is built when the transient is, not read out of the spec. The preview
/// draws it through that same expansion, so it is the train a run of the
/// source draws: the same for the same source, another for another name.
#[test]
fn a_noise_source_draws_the_train_a_run_of_it_draws() {
    let mut source = Component::new(1, ComponentType::CurrentSourceNoise, Point::origin());
    source.name = "I1".to_owned();
    source.params = "dc=2m na=1n nt=1u".to_owned();

    let spec =
        source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec");
    assert_eq!(preview_defect(&spec), None);

    let window = PreviewWindow {
        start: 0.0,
        stop: 20e-6,
        samples: 480,
    };
    let trace = draw_trace(&spec, "I1", window, timing(1e-3)).expect("drawn");
    let samples = curve_of(&trace);
    assert!(
        samples.iter().any(|(_, value)| *value != 2e-3),
        "a drawn train is not the flat level: {samples:?}"
    );
    assert!(
        samples
            .iter()
            .all(|(_, value)| (value - 2e-3).abs() < 10e-9),
        "a 1 nA RMS train stays within ten of it: {samples:?}"
    );
    assert_eq!(
        draw_trace(&spec, "I1", window, timing(1e-3)).expect("drawn"),
        trace
    );
    assert_ne!(
        draw_trace(&spec, "I2", window, timing(1e-3)).expect("drawn"),
        trace
    );
}

/// The TRRANDOM card, byte for byte, and the spec the engine's own parser makes
/// of it.
///
/// This is the pin for the whole family: the sheet spells the distribution,
/// the generator writes the integer the card carries, and every one of the five
/// positional fields arrives in the engine holding what was authored. A `1.0`
/// stays `1.0` — the emitter passes authored text through rather than
/// re-formatting it, which is what keeps a definition's realization line and a
/// placed adopter's deck line the same string.
#[test]
fn a_random_source_writes_the_card_the_engine_parses_field_for_field() {
    let mut source = Component::new(1, ComponentType::VoltageSourceRandom, Point::origin());
    source.name = "V1".to_owned();
    source.params = "type=gaussian ts=1u td=0 param1=1.0 param2=0".to_owned();

    assert_eq!(
        source_card_text(&source, ["in", "0"], fixture_source_data()).expect("card"),
        "V1 in 0 TRRANDOM(2 1u 0 1.0 0)"
    );

    let spec =
        source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec");
    let SourceSpec::TrRandom {
        distribution,
        sample_interval,
        delay,
        parameter1,
        parameter2,
    } = spec
    else {
        panic!("a TRRANDOM card parses as a TRRANDOM spec: {spec:?}");
    };
    assert_eq!(distribution, 2);
    assert_eq!(sample_interval, 1e-6);
    assert_eq!(delay, 0.0);
    assert_eq!(parameter1, 1.0);
    assert_eq!(parameter2, 0.0);
}

/// The same class as TRNOISE: the spec alone evaluates to a flat PARAM2, and
/// the preview draws the train a run draws, uniform samples within PARAM1 of
/// PARAM2.
#[test]
fn a_random_source_draws_samples_within_its_range() {
    let mut source = Component::new(1, ComponentType::CurrentSourceRandom, Point::origin());
    source.name = "I1".to_owned();
    source.params = "type=uniform ts=1u param1=1m param2=2m".to_owned();

    let spec =
        source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec");
    assert_eq!(preview_defect(&spec), None);

    let window = PreviewWindow {
        start: 0.0,
        stop: 40e-6,
        samples: 480,
    };
    let trace = draw_trace(&spec, "I1", window, timing(1e-3)).expect("drawn");
    let samples = curve_of(&trace);
    assert!(
        samples.iter().any(|(_, value)| (value - 2e-3).abs() > 1e-6),
        "a drawn train is not the flat PARAM2: {samples:?}"
    );
    assert!(
        samples
            .iter()
            .all(|(_, value)| (1e-3 - 1e-12..=3e-3 + 1e-12).contains(value)),
        "every sample lies within PARAM1 of PARAM2: {samples:?}"
    );
}

/// A missing file the generator *can* check is refused before there is a spec
/// at all, in the generator's own words, which name the component and the path
/// the user typed.
#[test]
fn an_absolute_data_file_that_is_not_there_is_refused_at_the_card() {
    let missing_file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/testdata/missing/bridge_step.csv");
    assert!(missing_file.is_absolute());
    assert!(!missing_file.exists(), "fixture must name a missing file");
    let mut source = Component::new(1, ComponentType::CurrentSourcePwlFile, Point::origin());
    source.name = "I1".to_owned();
    source.value = missing_file.to_string_lossy().into_owned();

    let error = source_spec(&source, fixture_source_data(), &PreviewVariables::none())
        .expect_err("the card cannot be written");
    assert!(error.contains("bridge_step.csv"), "{error}");
}

/// The same missing file, in a stimulus that stores the table: the preview
/// draws the stored bytes, and the line the library states still names the
/// file, as the stimulus does.
#[test]
fn a_definition_previews_the_table_it_stores_when_the_named_file_is_gone() {
    let mut definition =
        StimulusDefinition::new("bridge_step", ComponentType::VoltageSourcePwlFile)
            .expect("a definition");
    definition.params = "file=bridge_step_not_here.csv".to_owned();
    let without = StimulusRealization::of(
        &definition,
        SpanChoice::Transient,
        timing(4e-9),
        &PreviewVariables::none(),
        None,
    );
    assert!(without.defect.is_some(), "nothing stored, nothing to draw");

    // Bytes stored for another file name are never read for this one.
    definition.data_file = Some(StoredDataFile::new(
        "bridge_step.csv",
        "0 0\n1e-9 1.5\n3e-9 0.25\n".as_bytes(),
    ));
    let other_name = StimulusRealization::of(
        &definition,
        SpanChoice::Transient,
        timing(4e-9),
        &PreviewVariables::none(),
        None,
    );
    assert!(
        other_name.defect.is_some(),
        "another file's bytes are not read"
    );

    definition.data_file = Some(StoredDataFile::new(
        "bridge_step_not_here.csv",
        "0 0\n1e-9 1.5\n3e-9 0.25\n".as_bytes(),
    ));
    let with = StimulusRealization::of(
        &definition,
        SpanChoice::Transient,
        timing(4e-9),
        &PreviewVariables::none(),
        None,
    );
    assert_eq!(with.defect, None);
    let readouts = with.readouts.expect("a drawn table has extremes");
    assert!(readouts.minimum.abs() < 1e-9, "{readouts:?}");
    assert!((readouts.maximum - 1.5).abs() < 1e-2, "{readouts:?}");

    let card =
        crate::simulation::stimulus_realize::definition_card_text(&definition, DETACHED_NETS)
            .expect("card");
    assert!(card.contains("bridge_step_not_here.csv"), "{card}");
}

#[test]
fn file_previews_read_the_rows_under_each_cards_profile() {
    use rspice_core::device::pwl_file::{register_table, unregister_table};
    use rspice_core::netlist::PwlDataRule::{Ltspice, Native, Qspice};

    let path = format!("preview-profiles-{}.csv", uuid::Uuid::new_v4());
    let rows = b"0 1\n1u 10\n1u 4\n0 9\n1u 1\n2u 3\n";
    register_table(path.clone(), std::sync::Arc::from(&rows[..]));
    let spec = |data_rule| SourceSpec::PwlFile {
        path: path.clone(),
        time_scale: 1.0,
        value_scale: 1.0,
        time_offset: 0.0,
        value_offset: 0.0,
        delay: 0.0,
        repeat_from: None,
        wav_channel: None,
        data_rule,
    };
    assert!(preview_defect(&spec(Native)).is_some());
    for (rule, peak) in [(Ltspice, 5.0), (Qspice, 6.0)] {
        let source = spec(rule);
        assert_eq!(preview_defect(&source), None);
        let preview = super::table::Table::of(&source).unwrap().unwrap();
        assert_eq!(preview.rows(), 3);
        assert_eq!(preview.level_range(), (1.0, peak));
    }
    unregister_table(&path);
}

#[test]
fn a_repeated_table_keeps_the_engine_clock_and_levels_after_a_long_advance() {
    let path = crate::fixture_root::canonical_temp_dir()
        .join(format!("rspice-preview-clock-{}.csv", uuid::Uuid::new_v4()));
    std::fs::write(&path, "0 0\n1 1\n2 0\n").unwrap();
    let tick = 2.0_f64.powi(-34);
    for delay in [0., tick] {
        let spec = SourceSpec::PwlFile {
            path: path.to_string_lossy().into_owned(),
            time_scale: 5. * tick,
            value_scale: 3.,
            time_offset: (-1_310_720.0_f64).next_down(),
            value_offset: -1.,
            delay,
            repeat_from: Some(0.),
            wav_channel: None,
            data_rule: Default::default(),
        };
        let table = super::table::Table::of(&spec).unwrap().unwrap();
        assert_eq!(table.span(), 10. * tick);
        assert_eq!(table.level_range(), (-1., 2.));
        let peak = delay + tick;
        assert_eq!(table.extremes_between(peak, peak), Some((2., 2.)));
        assert_eq!(table.count_between(0., 3. * tick, 10), 1);
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_table_stops_repeating_when_the_cycle_counter_stalls() {
    let table = super::table::Table::of(&SourceSpec::Pwl {
        points: vec![(0., 0.), (1., 1.)],
        delay: 0.,
        repeat_from: Some(0.),
    })
    .unwrap()
    .unwrap();
    // The count cap also bounds the test on a broken implementation.
    assert!(table.count_between(1e20, 1e20, 8) <= 2);
}

/// A table of a hundred thousand rows is drawn from its own points: a spike
/// one row wide is in the band its column draws, the shape's own window is
/// the whole table, and the strip states the rows, the span and the extremes.
/// Sampled at the plot's columns, the spike fell between two of them.
#[test]
fn a_hundred_thousand_row_table_draws_a_spike_one_row_wide() {
    let folder = crate::fixture_root::canonical_temp_dir()
        .join(format!("rspice-preview-spike-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(folder.join("data")).expect("a scratch folder");
    let mut table = String::with_capacity(100_000 * 24);
    for row in 0..100_000_u32 {
        let level = if row == 54_321 { 1.0 } else { 0.0 };
        table.push_str(&format!("{:e} {level}\n", f64::from(row) * 1e-6));
    }
    std::fs::write(folder.join("data/spike.csv"), table).expect("a table");
    let mut definition =
        StimulusDefinition::new("spike", ComponentType::VoltageSourcePwlFile).expect("a stimulus");
    definition.params = "file=data/spike.csv".to_owned();

    let realization = StimulusRealization::of(
        &definition,
        SpanChoice::Fit,
        timing(1e-3),
        &PreviewVariables::none(),
        Some(&folder),
    );
    assert_eq!(realization.defect, None);
    assert!(
        realization.window.stop >= 99_999e-6,
        "the shape's own window is the whole table: {:?}",
        realization.window
    );
    let readouts = realization.readouts.expect("a drawn table");
    assert_eq!(readouts.maximum, 1.0, "the one-row spike was missed");
    assert_eq!(readouts.minimum, 0.0);
    let stated = |label: &str| {
        realization
            .derived
            .iter()
            .find(|readout| readout.label == label)
            .map(|readout| readout.reading.text(4))
    };
    assert_eq!(stated("rows").as_deref(), Some("100000"));
    assert_eq!(stated("max").as_deref(), Some("1 V"));
    let _ = std::fs::remove_dir_all(&folder);
}

/// A 20 ms recording is fitted over its own length, not the transient's
/// millisecond, and its strip names the channel it plays rather than a
/// repeat the card never asked for.
#[test]
fn a_recording_is_fitted_over_its_length_and_names_its_channel() {
    let folder = crate::fixture_root::canonical_temp_dir()
        .join(format!("rspice-preview-wav-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(folder.join("data")).expect("a scratch folder");
    // 160 samples of 16-bit mono PCM at 8 kHz: 20 ms of a slow ramp.
    let samples = (0..160_i16).map(|index| index * 100).collect::<Vec<_>>();
    let data_len = u32::try_from(samples.len() * 2).expect("small");
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&8000_u32.to_le_bytes());
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(folder.join("data/ramp.wav"), wav).expect("a recording");
    let mut definition =
        StimulusDefinition::new("ramp", ComponentType::VoltageSourcePwlFile).expect("a stimulus");
    definition.params = "file=data/ramp.wav".to_owned();

    let realization = StimulusRealization::of(
        &definition,
        SpanChoice::Fit,
        timing(1e-3),
        &PreviewVariables::none(),
        Some(&folder),
    );
    assert_eq!(realization.defect, None);
    assert!(
        realization.window.stop >= 19e-3,
        "the recording was fitted over less than its length: {:?}",
        realization.window
    );
    let labels = realization
        .derived
        .iter()
        .map(|readout| (readout.label.as_str(), readout.reading.text(4)))
        .collect::<Vec<_>>();
    assert!(
        labels.contains(&("channel", "0".to_owned())),
        "the channel is not named: {labels:?}"
    );
    assert!(
        !labels.iter().any(|(label, _)| *label == "repeats"),
        "a recording that does not repeat says so: {labels:?}"
    );
    let _ = std::fs::remove_dir_all(&folder);
}

/// A placed source's project-relative reference is found the way a run finds
/// it: against the project's folder first, then the copy its stimulus stores.
#[test]
fn a_placed_source_previews_the_file_a_run_would_read() {
    let folder = crate::fixture_root::canonical_temp_dir()
        .join(format!("rspice-preview-table-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(folder.join("data")).expect("a scratch folder");
    std::fs::write(folder.join("data/step.csv"), "0 0\n1e-9 2\n").expect("a table");
    let mut source = Component::new(1, ComponentType::VoltageSourcePwlFile, Point::origin());
    source.name = "V1".to_owned();
    source.params = "file=data/step.csv".to_owned();

    assert!(
        preview_defect(
            &source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec")
        )
        .is_some(),
        "relative to nothing, the file is not found"
    );
    let library = StimulusLibrary::default();
    assert_eq!(
        preview_defect(
            &source_spec(
                &source,
                project_source_data(Some(&folder), &library),
                &PreviewVariables::none()
            )
            .expect("spec")
        ),
        None,
    );

    let mut stimulus = StimulusDefinition::new("gone_step", ComponentType::VoltageSourcePwlFile)
        .expect("a stimulus");
    stimulus.params = "file=data/gone.csv".to_owned();
    stimulus.data_file = Some(StoredDataFile::new(
        "data/gone.csv",
        "0 0\n1e-9 3\n".as_bytes(),
    ));
    stimulus.use_on(&mut source).expect("use");
    let mut library = StimulusLibrary::default();
    library.insert(stimulus).expect("insert");
    assert_eq!(
        preview_defect(
            &source_spec(
                &source,
                project_source_data(Some(&folder), &library),
                &PreviewVariables::none()
            )
            .expect("spec")
        ),
        None
    );
    let _ = std::fs::remove_dir_all(&folder);
}

/// The library previews a stimulus's project-relative data file from the
/// project's data folder, the file a run of a follower reads.
#[test]
fn a_stimulus_previews_its_project_relative_file_from_the_project_folder() {
    let folder = crate::fixture_root::canonical_temp_dir()
        .join(format!("rspice-library-table-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(folder.join("data")).expect("a scratch folder");
    std::fs::write(folder.join("data/ramp.csv"), "0 0\n1e-9 2.5\n2e-9 2.5\n").expect("a table");
    let mut definition =
        StimulusDefinition::new("ramp", ComponentType::VoltageSourcePwlFile).expect("a definition");
    definition.params = "file=data/ramp.csv".to_owned();

    let unbound = StimulusRealization::of(
        &definition,
        SpanChoice::Transient,
        timing(2e-9),
        &PreviewVariables::none(),
        None,
    );
    assert!(
        unbound.defect.is_some(),
        "relative to nothing, the file is not found"
    );
    let bound = StimulusRealization::of(
        &definition,
        SpanChoice::Transient,
        timing(2e-9),
        &PreviewVariables::none(),
        Some(&folder),
    );
    assert_eq!(bound.defect, None);
    let readouts = bound.readouts.expect("a drawn table has extremes");
    assert!((readouts.maximum - 2.5).abs() < 1e-2, "{readouts:?}");
    let _ = std::fs::remove_dir_all(&folder);
}

/// The project's own file wins over the copy the stimulus stores: the
/// library draws what a run of a follower reads, and the stored copy only
/// where nothing locates the file.
#[test]
fn a_stimulus_previews_the_projects_file_rather_than_its_stored_copy() {
    let folder = crate::fixture_root::canonical_temp_dir()
        .join(format!("rspice-library-table-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(folder.join("data")).expect("a scratch folder");
    std::fs::write(folder.join("data/ramp.csv"), "0 0\n1e-9 2.5\n2e-9 2.5\n").expect("a table");
    let mut definition =
        StimulusDefinition::new("ramp", ComponentType::VoltageSourcePwlFile).expect("a definition");
    definition.params = "file=data/ramp.csv".to_owned();
    definition.data_file = Some(
        rspice_design::stimulus_library::definition::StoredDataFile::new(
            "data/ramp.csv",
            b"0 0\n1e-9 9\n2e-9 9\n".to_vec(),
        ),
    );

    let stored = StimulusRealization::of(
        &definition,
        SpanChoice::Transient,
        timing(2e-9),
        &PreviewVariables::none(),
        None,
    );
    assert_eq!(stored.defect, None, "the stored copy stands in");
    let readouts = stored.readouts.expect("a drawn table has extremes");
    assert!((readouts.maximum - 9.0).abs() < 1e-2, "{readouts:?}");

    let project = StimulusRealization::of(
        &definition,
        SpanChoice::Transient,
        timing(2e-9),
        &PreviewVariables::none(),
        Some(&folder),
    );
    assert_eq!(project.defect, None);
    let readouts = project.readouts.expect("a drawn table has extremes");
    assert!((readouts.maximum - 2.5).abs() < 1e-2, "{readouts:?}");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn finite_readout_midpoints_preserve_large_levels_and_tiny_rails() {
    for level in [f64::MAX, -f64::MAX, f64::from_bits(1)] {
        assert_eq!(
            WaveformReadouts::spanning(level, level).unwrap().midpoint,
            level
        );
    }
}

#[test]
fn the_timing_caption_names_the_transient_and_whether_the_test_holds_one() {
    let mut auto = PreviewTiming {
        automatic_step: true,
        tstop: 8e-9,
        from_analysis: true,
        ..PreviewTiming::default()
    };
    assert_eq!(auto.caption(), "TRAN 8 ns · TSTEP auto");
    auto.tmax = Some(2e-9);
    assert_eq!(auto.caption(), "TRAN 8 ns · TSTEP auto · TMAX 2 ns");
    auto.unread_stop = true;
    assert_eq!(auto.caption(), "Drawn to 8 ns · TSTEP auto · TMAX 2 ns");
    assert_eq!(
        PreviewTiming {
            tstep: 1e-8,
            tstop: 1e-3,
            from_analysis: true,
            ..PreviewTiming::default()
        }
        .caption(),
        "TRAN 1 ms · TSTEP 10 ns"
    );
    assert_eq!(
        PreviewTiming {
            tstep: 2.5e-9,
            tstop: 1.5e-6,
            from_analysis: true,
            ..PreviewTiming::default()
        }
        .short_caption(),
        "TRAN 1.5 µs"
    );
    assert!(
        PreviewTiming {
            tstep: 1e-8,
            tstop: 1e-3,
            from_analysis: false,
            ..PreviewTiming::default()
        }
        .caption()
        .starts_with("Default TRAN 1 ms")
    );
}

#[test]
fn a_window_of_fewer_than_two_samples_is_no_curve() {
    let mut source = Component::new(1, ComponentType::VoltageSource, Point::origin());
    source.name = "V1".to_owned();
    source.value = "1.8".to_owned();
    let spec =
        source_spec(&source, fixture_source_data(), &PreviewVariables::none()).expect("spec");

    for window in [
        PreviewWindow {
            start: 0.0,
            stop: 1e-3,
            samples: 1,
        },
        // A window that starts where it stops is not a window either, and a
        // caller that hands one over gets nothing rather than a point drawn as
        // if it were a shape.
        PreviewWindow {
            start: 1e-3,
            stop: 1e-3,
            samples: 64,
        },
    ] {
        assert_eq!(
            sample_trace(&spec, window, timing(1e-3)),
            WaveformTrace::Curve(Vec::new())
        );
    }
    assert!(WaveformReadouts::of(&[]).is_none());
}

/// In the browser a follower of a File stimulus previews the table the
/// stimulus stores, read from its bytes in the engine's memory: there is no
/// file to read, and none is written.
#[test]
fn the_browser_previews_a_stored_table_from_its_bytes() {
    let mut stimulus = crate::state::stimulus_library::definition::StimulusDefinition::new(
        "bench_table",
        ComponentType::VoltageSourcePwlFile,
    )
    .expect("a stimulus");
    stimulus.params = "file=data/bench.csv".to_owned();
    stimulus.data_file = Some(StoredDataFile::new(
        "data/bench.csv",
        "0 0\n1e-6 4\n".as_bytes(),
    ));
    let mut follower = Component::new(1, ComponentType::VoltageSource, Point::origin());
    follower.name = "V1".to_owned();
    stimulus.use_on(&mut follower).expect("use");
    let mut library = StimulusLibrary::default();
    library.insert(stimulus).expect("insert");
    let browser = rspice_simulation::netlist_gen::NetlistSourceData::project(
        &crate::simulation::table_route::KeptTables,
        None,
        &library,
    );

    let spec = source_spec(&follower, browser, &PreviewVariables::none()).expect("the follower");
    assert_eq!(preview_defect(&spec), None);
    let table = super::table::Table::of(&spec)
        .expect("a table")
        .expect("read from the stored bytes");
    assert_eq!(table.rows(), 2);
    assert_eq!(table.level_range(), (0.0, 4.0));
}

/// The browser reads only the tables stimuli store, so its runs are never
/// told that the file a line names is out of reach: that would be every run
/// there. The desktop reads named files, and still says when it fell back to
/// the stored copy.
#[test]
fn only_a_host_that_reads_named_files_says_a_run_took_the_stored_copy() {
    use rspice_simulation::netlist_gen::{NetlistGenerator, NetlistSourceData, NetlistSourceHost};

    let file = format!("unreachable-{}.csv", uuid::Uuid::new_v4());
    let mut stimulus = crate::state::stimulus_library::definition::StimulusDefinition::new(
        "bench_table",
        ComponentType::VoltageSourcePwlFile,
    )
    .expect("a stimulus");
    stimulus.params = format!("file={file}");
    stimulus.data_file = Some(StoredDataFile::new(&file, "0 0\n1e-6 4\n".as_bytes()));
    let mut follower = Component::new(1, ComponentType::VoltageSource, Point::new(4, 4));
    follower.name = "V1".to_owned();
    stimulus.use_on(&mut follower).expect("use");
    let mut library = StimulusLibrary::default();
    library.insert(stimulus).expect("insert");
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components.push(follower);
    let told = |host: &dyn NetlistSourceHost| {
        let result =
            NetlistGenerator::new(&schematic, NetlistSourceData::project(host, None, &library))
                .finish(&[], &[]);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("stores in the project"))
    };

    assert!(
        !told(&crate::simulation::table_route::KeptTables),
        "the browser says nothing of a file it never reads"
    );
    assert!(
        told(&crate::simulation::table_route::SourceFiles),
        "the desktop says it read the stored copy"
    );
}
