//! The Stimuli page's own readings, without a frame: the verdict a row
//! states, the cell that names what drives it, what the bar offers for a
//! selection, and the bar's fact counting what the test drives otherwise.

use super::verbs::Offer;
use super::{
    Tone, ac_words, component_of, drawn_words, driven_otherwise, duplicate_port_note, port_verdict,
    readers_cell, reading, row_key, source_verdict,
};
use crate::simulation::placed_sources::{Following, placed_rf_ports, placed_sources};
use crate::simulation::plan::{AnalysisKind, SimulationPlan};
use crate::state::stimulus_library::definition::{StimulusDefinition, StimulusKind};
use crate::state::{Component, ComponentType, Point, SchematicState, StimulusLibrary};

fn schematic_with(components: Vec<Component>) -> SchematicState {
    let mut schematic = SchematicState::default();
    schematic.document_mut_for_test().components = components;
    schematic
}

fn rf_port(id: u64, name: &str, params: &str) -> Component {
    let mut component =
        Component::new(id, ComponentType::RfPort, Point::origin()).with_name_value(name, "");
    component.params = params.to_owned();
    component
}

fn plan_with(kind: AnalysisKind, enabled: bool) -> SimulationPlan {
    let mut plan = SimulationPlan::empty();
    let (instance, _) = plan.insert(kind).expect("the fixture analysis inserts");
    plan.set_enabled(instance, enabled)
        .expect("the fixture analysis takes its enabled flag");
    plan
}

/// An S-parameter testbench places its excitations as RF ports, and this
/// page told the reader the design places no sources at all — a warning, on
/// the correct setup of the flow the product is sharpest at. Driven is the
/// normal state, so the card says nothing.
#[test]
fn an_s_parameter_bench_driven_by_ports_states_nothing() {
    let schematic = schematic_with(vec![rf_port(1, "P1", "port=1"), rf_port(2, "P2", "port=2")]);
    let ports = placed_rf_ports(&schematic, Some(&plan_with(AnalysisKind::SParameter, true)));
    assert_eq!(port_verdict(&[], &ports), None);
}

/// The note names the numbers, because they are what the reader opens next.
#[test]
fn the_duplicate_port_note_names_the_numbers_it_found() {
    let one = duplicate_port_note(&[2]);
    assert!(one.starts_with("Port number 2 is claimed"), "{one}");

    let many = duplicate_port_note(&[1, 3]);
    assert!(many.starts_with("Port numbers 1, 3 are claimed"), "{many}");
}

/// A collision is a finding once something indexes the ports, and a bench
/// still being drawn is not.
#[test]
fn colliding_port_numbers_are_a_finding_only_once_a_run_reads_them() {
    let schematic = schematic_with(vec![rf_port(1, "P1", "port=1"), rf_port(2, "P2", "port=1")]);

    let read = placed_rf_ports(&schematic, Some(&plan_with(AnalysisKind::SParameter, true)));
    assert_eq!(
        port_verdict(&[], &read),
        Some(("ports share a number".to_owned(), Tone::Warn))
    );

    let unread = placed_rf_ports(&schematic, None);
    assert_eq!(
        port_verdict(&[], &unread),
        Some(("ports with no S-parameter run".to_owned(), Tone::Warn)),
        "with nothing indexing them the bench is unfinished, not miswired"
    );
}

/// Ports and no run that reads them is the one finding a ports-only bench
/// can carry, and a disabled `.sp` is the same finding: the run this plan
/// would dispatch does not contain it.
#[test]
fn ports_are_a_finding_when_nothing_reads_them_and_they_are_all_there_is() {
    let schematic = schematic_with(vec![rf_port(1, "P1", "port=1")]);
    for plan in [
        None,
        Some(plan_with(AnalysisKind::SParameter, false)),
        Some(plan_with(AnalysisKind::Transient, true)),
    ] {
        let ports = placed_rf_ports(&schematic, plan.as_ref());
        assert_eq!(
            port_verdict(&[], &ports),
            Some(("ports with no S-parameter run".to_owned(), Tone::Warn)),
            "{plan:?}"
        );
    }
}

/// The source verdicts are unchanged by any of this, including beside a
/// port that nothing reads: a termination in a transient testbench is the
/// ordinary state, not a finding.
#[test]
fn the_source_verdicts_are_what_they_were() {
    let schematic = schematic_with(vec![
        Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V1", "0"),
        rf_port(2, "P1", "port=1"),
    ]);
    let transient = plan_with(AnalysisKind::Transient, true);
    let sources = placed_sources(
        &schematic,
        &StimulusLibrary::default(),
        None,
        Some(&transient),
    );
    let ports = placed_rf_ports(&schematic, Some(&transient));
    assert_eq!(
        source_verdict(&sources),
        None,
        "every source read is the normal state, and states nothing"
    );
    assert_eq!(
        port_verdict(&sources, &ports),
        None,
        "a termination beside driving sources is the ordinary state"
    );
}

/// An AC analysis solves an operating point, which reads the supply's DC
/// value: a plan with only AC reads VDD, and the page warns about nothing.
#[test]
fn a_plan_with_only_ac_reads_the_supply_and_warns_about_nothing() {
    let schematic = schematic_with(vec![
        Component::new(1, ComponentType::VoltageSource, Point::origin())
            .with_name_value("VDD", "1.8"),
    ]);
    let ac_only = plan_with(AnalysisKind::Ac, true);
    let ac = ac_only.instances()[0].display_name().to_owned();
    let sources = placed_sources(
        &schematic,
        &StimulusLibrary::default(),
        None,
        Some(&ac_only),
    );

    assert_eq!(source_verdict(&sources), None);
    assert_eq!(
        readers_cell(&sources[0].consumers, ("no reader", Tone::Warn)),
        (format!("{ac} \u{00b7} DC bias"), Tone::Neutral)
    );
}

/// A design whose one source follows `sensor_drive`, and its library.
fn following_design() -> (SchematicState, StimulusLibrary) {
    let mut definition = StimulusDefinition::new("sensor_drive", ComponentType::VoltageSourceSin)
        .expect("definition");
    definition.value = "0".to_owned();
    definition.params = "va=3m freq=1k".to_owned();
    let mut component = Component::new(1, ComponentType::VoltageSourceSin, Point::origin())
        .with_name_value("V1", "0");
    definition
        .use_on(&mut component)
        .expect("the fixture instance is of the stimulus's own type");
    let mut library = StimulusLibrary::default();
    library.insert(definition).expect("insert");
    (schematic_with(vec![component]), library)
}

/// The Drawn column names the stimulus a source follows, by the name the
/// library holds now, and marks only a stimulus that is gone.
#[test]
fn the_drawn_cell_names_the_stimulus_the_drawing_follows() {
    let (schematic, mut library) = following_design();
    let sources = placed_sources(&schematic, &library, None, None);
    let source = sources.first().expect("the fixture places one source");
    assert!(matches!(&source.follows, Following::Stimulus { name, .. } if name == "sensor_drive"));
    assert_eq!(
        drawn_words(source, reading(4)),
        ("sensor_drive".to_owned(), Tone::Neutral)
    );

    let id = source.follows.stimulus().expect("it follows a stimulus");
    library.delete(id).expect("the stimulus is in the library");
    let sources = placed_sources(&schematic, &library, None, None);
    let source = sources.first().expect("the fixture places one source");
    assert_eq!(source.follows, Following::Missing);
    assert_eq!(
        drawn_words(source, reading(4)),
        ("missing stimulus".to_owned(), Tone::Warn)
    );
}

/// The Drawn and AC columns spell a number as a Results readout does, to the
/// reader's significant digits, and the AC magnitude carries its source's
/// unit.
#[test]
fn the_drawn_and_ac_columns_read_as_readouts() {
    let mut supply = Component::new(1, ComponentType::VoltageSource, Point::origin())
        .with_name_value("V1", "3.3");
    supply.params = "ac=1".to_owned();
    let mut tone = Component::new(2, ComponentType::VoltageSourceSin, Point::origin())
        .with_name_value("V2", "0");
    tone.params = "va=1 freq=1k".to_owned();
    let mut bias = Component::new(3, ComponentType::CurrentSource, Point::origin())
        .with_name_value("I1", "1m");
    bias.params = "ac=2m acphase=90".to_owned();
    let sources = placed_sources(
        &schematic_with(vec![supply, tone, bias]),
        &StimulusLibrary::default(),
        None,
        None,
    );
    let words = |reference: &str| {
        let source = sources
            .iter()
            .find(|source| source.reference == reference)
            .expect("the fixture places the source");
        (
            drawn_words(source, reading(4)).0,
            ac_words(source, reading(4)),
        )
    };
    assert_eq!(
        words("V1"),
        (
            "DC / AC \u{b7} 3.3 V".to_owned(),
            Some(("1 V".to_owned(), "0".to_owned()))
        )
    );
    assert_eq!(words("V2"), ("Sinusoidal \u{b7} 1 kHz".to_owned(), None));
    assert_eq!(
        words("I1"),
        (
            "DC / AC \u{b7} 1 mA".to_owned(),
            Some(("2 mA".to_owned(), "90".to_owned()))
        )
    );
}

/// A source drawn on the sheet follows nothing, so it is shown and assigned
/// but has no stimulus to open; one that follows a stimulus opens it.
#[test]
fn only_a_source_driven_by_a_stimulus_opens_one() {
    let schematic = schematic_with(vec![
        Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V1", "0"),
    ]);
    let sources = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
    let offer = Offer::of("tb", &sources, &[], &[0]);
    assert_eq!(offer.show, Ok((None, 1)));
    assert_eq!(offer.assign, Ok((vec![1], StimulusKind::Voltage)));
    assert!(offer.open.is_err(), "{:?}", offer.open);

    let (schematic, library) = following_design();
    let sources = placed_sources(&schematic, &library, None, None);
    let offer = Offer::of("tb", &sources, &[], &[0]);
    assert_eq!(offer.open, Ok("sensor_drive".to_owned()));
}

/// Open in Stimulus Library follows one rule whichever row leads: the
/// selected sources driven by exactly one stimulus open it, a source driven
/// as drawn among them included, and two stimuli are refused by name.
#[test]
fn open_is_offered_while_the_selection_is_driven_by_one_stimulus() {
    let mut library = StimulusLibrary::default();
    let mut components = Vec::new();
    for (id, reference, stimulus) in [
        (1, "V1", Some("sensor_drive")),
        (2, "V2", Some("ramp")),
        (3, "V3", None),
    ] {
        let mut component = Component::new(id, ComponentType::VoltageSourceSin, Point::origin())
            .with_name_value(reference, "0");
        component.params = "va=1 freq=1k".to_owned();
        if let Some(name) = stimulus {
            let mut definition =
                StimulusDefinition::new(name, ComponentType::VoltageSourceSin).expect("definition");
            definition.params = "va=1 freq=1k".to_owned();
            definition
                .use_on(&mut component)
                .expect("the fixture instance is of the stimulus's own type");
            library.insert(definition).expect("insert");
        }
        components.push(component);
    }
    let sources = placed_sources(&schematic_with(components.clone()), &library, None, None);
    let open = |rows: &[usize]| Offer::of("tb", &sources, &[], rows).open;

    assert_eq!(open(&[0, 2]), Ok("sensor_drive".to_owned()));
    assert_eq!(open(&[2, 0]), Ok("sensor_drive".to_owned()));
    assert_eq!(
        open(&[0, 1]),
        Err(
            "The selected sources are driven by 2 stimuli, sensor_drive and ramp. Select the \
             sources of one."
                .to_owned()
        )
    );
    assert_eq!(
        open(&[2]),
        Err("V3 has values of its own and follows no stimulus.".to_owned())
    );

    // A source whose stimulus was deleted says that, not that it follows
    // nothing.
    let ramp = library.by_name("ramp").expect("ramp").id();
    assert!(library.delete(ramp).is_some());
    let sources = placed_sources(&schematic_with(components), &library, None, None);
    assert_eq!(
        Offer::of("tb", &sources, &[], &[1]).open,
        Err("V2 follows a stimulus the project no longer has.".to_owned())
    );
}

/// Assign reaches the selected sources a test can choose for, and says on
/// the status line which of the rest it left as drawn and why.
#[test]
fn assign_leaves_a_source_drawn_in_a_cell_and_says_so() {
    let schematic = schematic_with(vec![
        Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V1", "0"),
        Component::new(2, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V2", "0"),
        Component::new(3, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V3", "0"),
    ]);
    let mut sources = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
    for (row, instance) in [(1, "XA"), (2, "XB")] {
        sources[row].occurrence = Some(
            crate::state::InstancePath::root()
                .child(instance)
                .expect("an instance name"),
        );
    }

    let both = Offer::of("tb", &sources, &[], &[0, 1]);
    assert_eq!(both.assign, Ok((vec![1], StimulusKind::Voltage)));
    assert_eq!(
        both.left_as_drawn.as_deref(),
        Some("/XA/V2 was left as drawn: a test chooses stimuli only for the sources drawn on tb.")
    );
    let all = Offer::of("tb", &sources, &[], &[0, 1, 2]);
    assert_eq!(
        all.left_as_drawn.as_deref(),
        Some(
            "2 sources were left as drawn, /XA/V2 and /XB/V3: a test chooses stimuli only for \
             the sources drawn on tb."
        )
    );

    let on_testbench = Offer::of("tb", &sources, &[], &[0]);
    assert_eq!(on_testbench.left_as_drawn, None);
    let in_cell = Offer::of("tb", &sources, &[], &[1]);
    assert!(in_cell.assign.is_err() && in_cell.left_as_drawn.is_none());
}

/// Nothing selected offers nothing, a port is only shown, and one stimulus
/// is never offered to a voltage source and a current source at once.
#[test]
fn assign_is_offered_to_sources_of_one_quantity() {
    let schematic = schematic_with(vec![
        Component::new(1, ComponentType::VoltageSourcePulse, Point::origin())
            .with_name_value("V1", "0"),
        Component::new(2, ComponentType::CurrentSource, Point::origin())
            .with_name_value("I1", "1m"),
        rf_port(3, "P1", "port=1"),
    ]);
    let sources = placed_sources(&schematic, &StimulusLibrary::default(), None, None);
    let ports = placed_rf_ports(&schematic, None);

    let none = Offer::of("tb", &sources, &ports, &[]);
    assert!(none.show.is_err() && none.assign.is_err() && none.open.is_err());

    let port = Offer::of("tb", &sources, &ports, &[2]);
    assert!(port.show.is_ok());
    assert!(port.assign.is_err() && port.open.is_err());

    let mixed = Offer::of("tb", &sources, &ports, &[0, 1]);
    assert_eq!(
        mixed.assign,
        Err("Select voltage sources or current sources, not both.".to_owned())
    );
}

/// A row's key gives back the component it names, at any occurrence.
#[test]
fn a_row_key_names_its_component() {
    let path = crate::state::InstancePath::root()
        .child("XA")
        .expect("an instance name");
    assert_eq!(component_of(&row_key(Some(&path), 41)), Some(41));
    assert_eq!(component_of(&row_key(None, 7)), Some(7));
}

/// The bar's fact counts the sources the test drives differently from the
/// drawing, says so when it drives them all as drawn, each in a long and a
/// short form, and says nothing of a design that places none.
#[test]
fn the_bar_counts_what_the_test_drives_otherwise() {
    let (schematic, library) = following_design();
    let mut sources = placed_sources(&schematic, &library, None, None);
    assert_eq!(
        driven_otherwise(&sources),
        Some([
            "every source as drawn".to_owned(),
            "all as drawn".to_owned()
        ])
    );
    sources[0].test = crate::simulation::placed_sources::TestDrive::Missing("gone".to_owned());
    assert_eq!(
        driven_otherwise(&sources),
        Some([
            "1 of 1 driven differently".to_owned(),
            "1 of 1 differ".to_owned()
        ])
    );
    assert_eq!(driven_otherwise(&[]), None);
}
